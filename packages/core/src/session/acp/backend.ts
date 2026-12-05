export * as AcpBackend from "./backend.js"

import type { Model } from "@opencode/schema/model"
import type { Provider } from "@opencode/schema/provider"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Option } from "effect"
import type { connect } from "#acp-connection"
import { Flag } from "../../flag.js"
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

export interface Interface {
  readonly get: (providerID: Provider.ID, flags?: Option.Option<Flag.Interface>) => Effect.Effect<Descriptor | undefined>
  readonly has: (providerID: Provider.ID, flags?: Option.Option<Flag.Interface>) => Effect.Effect<boolean>
}

export const builtins: readonly Descriptor[] = [antigravityBackend]

export class Service extends Context.Service<Service, Interface>()("@opencode/AcpBackend") {}

export const layer = (backends: readonly Descriptor[] = builtins) => {
  const byProvider = new Map(backends.map((backend) => [backend.providerID, backend]))
  if (byProvider.size !== backends.length || new Set(backends.map((backend) => backend.id)).size !== backends.length)
    throw new Error("ACP backend and provider IDs must be unique")
  const get = Effect.fnUntraced(function* (providerID: Provider.ID, flags?: Option.Option<Flag.Interface>) {
    const backend = byProvider.get(providerID)
    if (!backend) return undefined
    if (backend.flag && flags && Option.isSome(flags) && !(yield* flags.value.enabled(backend.flag))) return undefined
    return backend
  })
  return Layer.succeed(
    Service,
    Service.of({
      get,
      has: (providerID, flags) => get(providerID, flags).pipe(Effect.map((backend) => backend !== undefined)),
    }),
  )
}

export const node = makeLocationNode({ service: Service, layer: layer(), deps: [] })
