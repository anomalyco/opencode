export * as ThinkingSignature from "./thinking-signature.js"

import { LanguageModel } from "@opencode/ai/effect"
import { Api } from "@opencode/ai/internal"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Layer } from "effect"
import type { SessionRunnerModel } from "./runner/model.js"

export interface Interface {
  /** Requires thinking signatures on a route that rejected an empty one, unless the model's compatibility already decides. */
  readonly apply: (resolved: SessionRunnerModel.Resolved) => SessionRunnerModel.Resolved
  /** Records that this route rejected a thinking block sent back with an empty signature. */
  readonly reject: (resolved: SessionRunnerModel.Resolved) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ThinkingSignature") {}

// Per route, not per Session or Location: every Session on the route shares what one of them learned.
const key = (resolved: SessionRunnerModel.Resolved) => {
  const baseURL = Api.record(resolved.model.api).baseURL
  return `${resolved.ref.providerID}/${resolved.ref.id}/${typeof baseURL === "string" ? baseURL : ""}`
}

const layer = Layer.sync(Service, () => {
  const rejected = new Set<string>()
  return Service.of({
    apply: (resolved) =>
      resolved.model.compatibility?.requireSignature !== undefined || !rejected.has(key(resolved))
        ? resolved
        : {
            ...resolved,
            model: LanguageModel.update(resolved.model, {
              compatibility: { ...resolved.model.compatibility, requireSignature: true },
            }),
          },
    reject: (resolved) => {
      rejected.add(key(resolved))
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
