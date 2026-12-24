import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Effect, Layer, Schema } from "effect"
import { Config } from "@opencode/core/config"
import { ConfigPluginSource } from "@opencode/core/config/plugin/source"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Document, Info } from "@opencode/schema/config"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "../fixture/location"
import { tmpdir } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"

const it = testEffect(Layer.merge(AppNodeBuilder.build(LayerNode.group([FSUtil.node])), Watcher.testLayer))
const decode = Schema.decodeUnknownSync(Info)

describe("ConfigPluginSource", () => {
  it.live("expands ~/ plugin paths to the home directory", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const home = path.join(tmp.path, "home")
          const plugin = path.join(home, "rel/p")
          yield* Effect.promise(async () => {
            await fs.mkdir(plugin, { recursive: true })
            await Bun.write(path.join(plugin, "index.js"), "export default { id: 'probe', setup() {} }\n")
          })
          const operations = yield* Effect.gen(function* () {
            const source = yield* ConfigPluginSource.Service
            return yield* source.operations()
          }).pipe(
            Effect.scoped,
            Effect.provide(ConfigPluginSource.layer),
            Effect.provide(
              Config.testLayer([new Document({ type: "document", info: decode({ plugins: [{ package: "~/rel/p" }] }) })]),
            ),
            Effect.provideService(Global.Service, Global.Service.of({ ...Global.make(), home })),
            Effect.provideService(
              Location.Service,
              Location.Service.of(location({ directory: AbsolutePath.make(tmp.path) })),
            ),
          )
          expect(operations).toEqual([expect.objectContaining({ type: "add", target: plugin })])
        }),
      ),
    ),
  )
})
