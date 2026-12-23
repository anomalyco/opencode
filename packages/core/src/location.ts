import path from "path"
import { Context, Effect, Layer } from "effect"
import { Info, Ref, response } from "@opencode/schema/location"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { EnvironmentHost } from "./environment/host.js"
import { Project } from "./project.js"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeLocationNode, tags } from "@opencode/util/effect/app-node"

export * as Location from "./location.js"

export { Info, Ref, response }

export interface Interface extends Info {
  readonly vcs?: Project.Vcs
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Location") {}

export const node = LayerNode.unbound(Service, tags.values.location)

const layer = (ref: Ref) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const fs = yield* FSUtil.Service
      const global = yield* Global.Service
      const project = yield* Project.Service
      const host = yield* EnvironmentHost.Service
      const local = ref.workspaceID === undefined && host.available
      // Location.node builds alongside FileSystem.node, so avoid creating or unarchiving
      // a Project row for a local path that FileSystem.node is about to reject. Requests
      // without a directory fall back to the server's cwd, usually home or the filesystem
      // root, so naming either of those must not register it as a Project.
      const persist =
        ref.workspaceID !== undefined ||
        (local && (yield* fs.isDir(ref.directory)) && !(yield* isRootOrHome(fs, global, ref.directory)))
      const resolved = yield* project.resolve(ref.directory, { persist, local })
      return Service.of({
        directory: ref.directory,
        workspaceID: ref.workspaceID,
        project: { id: resolved.id, directory: resolved.directory, canonical: resolved.canonical },
        vcs: resolved.vcs,
      })
    }),
  )

const isRootOrHome = Effect.fnUntraced(function* (fs: FSUtil.Interface, global: Global.Interface, input: string) {
  const directory = yield* fs.resolve(input)
  return path.dirname(directory) === directory || directory === (yield* fs.resolve(global.home))
})

// What every bound Location stands on, whatever its directory.
export const dependencies = [EnvironmentHost.node, FSUtil.node, Global.node, Project.node] as const

export const boundNode = (ref: Ref) =>
  makeLocationNode({
    service: Service,
    layer: layer(ref),
    deps: dependencies,
  })
