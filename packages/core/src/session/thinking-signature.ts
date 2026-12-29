export * as ThinkingSignature from "./thinking-signature.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Layer } from "effect"
import { SessionRunnerModel } from "./runner/model.js"

export interface Interface {
  /** Requires thinking signatures on a route that rejected an empty one, unless the model's compatibility already decides. */
  readonly apply: (resolved: SessionRunnerModel.Resolved) => SessionRunnerModel.Resolved
  /** Records that this route rejected a thinking block sent back with an empty signature. */
  readonly reject: (resolved: SessionRunnerModel.Resolved) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ThinkingSignature") {}

const layer = Layer.sync(Service, () => {
  const rejected = new Set<string>()
  return Service.of({
    apply: (resolved) =>
      resolved.model.compatibility?.requireSignature !== undefined || !rejected.has(SessionRunnerModel.routeKey(resolved))
        ? resolved
        : {
            ...resolved,
            model: {
              ...resolved.model,
              compatibility: { ...resolved.model.compatibility, requireSignature: true },
            },
          },
    reject: (resolved) => {
      rejected.add(SessionRunnerModel.routeKey(resolved))
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
