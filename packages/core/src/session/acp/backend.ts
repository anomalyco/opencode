export * as AcpBackend from "./backend.js"

import type { Model } from "@opencode/schema/model"
import type { Provider } from "@opencode/schema/provider"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Layer, type Effect } from "effect"
import type { connect } from "#acp-connection"
import type { Flag } from "../../flag.js"
import { antigravityBackend } from "../../plugin/provider/antigravity/backend.js"
import type { ToolAdapter } from "./tool.js"

export type Peer = Omit<Awaited<ReturnType<typeof connect>>, "session" | "setConfig" | "extension"> & {
  readonly legacy?: boolean
  readonly select?: (id: string) => Promise<void>
}

type Target = {
  readonly modelID?: string
  readonly onContextLimit?: (size: number) => Effect.Effect<void>
}

export interface Descriptor {
  readonly id: string
  readonly name: string
  readonly providerID: Provider.ID
  readonly command: readonly [string, ...string[]]
  readonly flag?: Flag.Key
  readonly connect: (...args: Parameters<typeof connect>) => Promise<Peer>
  readonly loadTools: () => Promise<ToolAdapter>
  readonly resolve: (available: readonly Model.Info[], model: Model.Ref, directory: string) => Target | undefined
  readonly unavailable?: (model: Model.Ref) => string
}

export const builtins: readonly Descriptor[] = [antigravityBackend]

export class Service extends Context.Service<Service, ReadonlyMap<Provider.ID, Descriptor>>()("@opencode/AcpBackend") {}

export const layer = (backends: readonly Descriptor[] = builtins) => {
  const byProvider = new Map(backends.map((backend) => [backend.providerID, backend]))
  if (byProvider.size !== backends.length || new Set(backends.map((backend) => backend.id)).size !== backends.length)
    throw new Error("ACP backend and provider IDs must be unique")
  return Layer.succeed(Service, byProvider)
}

export const node = makeLocationNode({ service: Service, layer: layer(), deps: [] })
