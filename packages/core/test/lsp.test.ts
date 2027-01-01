import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Effect, Schema } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Location } from "@opencode/core/location"
import { Lsp } from "@opencode/core/lsp"
import { ConfigLspPlugin } from "@opencode/core/config/plugin/lsp"
import { Document, Info } from "@opencode/schema/config"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tempLocationLayer } from "./fixture/location"
import { testEffect } from "./lib/effect"
import { host } from "./plugin/host"

const decode = Schema.decodeUnknownSync(Info)

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Location.node, Lsp.node]), [Location.node.replace(tempLocationLayer)]),
)

const pluginHost = (service: Lsp.Interface) =>
  host({
    lsp: {
      transform: service.transform,
      reload: service.reload,
      status: () => Effect.sync(() => service.status()),
      diagnostics: service.diagnostics,
      definition: service.definition,
      references: service.references,
      hover: service.hover,
      request: service.request,
    },
  })

it.live("config registers and disables language servers", () =>
  Effect.gen(function* () {
    const service = yield* Lsp.Service
    const info = decode({
      lsp: {
        fake: { command: ["fake-lsp"], extensions: [".fake"] },
        off: { command: ["off-lsp"], disabled: true },
      },
    })
    yield* ConfigLspPlugin.Plugin.effect(pluginHost(service)).pipe(
      Effect.provide(Config.testLayer([new Document({ type: "document", info })])),
    )
    const names = service.status().map((server) => server.name)
    expect(names).toEqual(["fake"])
  }),
)

it.live("returns diagnostics, definition and hover from a server", () =>
  Effect.gen(function* () {
    const location = yield* Location.Service
    const service = yield* Lsp.Service
    const file = path.join(location.directory, "sample.fake")
    yield* Effect.promise(() => fs.writeFile(file, "x"))
    yield* service.transform((editor) =>
      editor.set({
        name: "fake",
        command: [process.execPath, path.resolve(import.meta.dir, "fixture/fake-lsp.mjs")],
        extensions: [".fake"],
      }),
    )
    const diagnostics = yield* service.diagnostics({ file })
    expect(diagnostics).toMatchObject([{ message: "fake diagnostic" }])
    const definition = yield* service.definition({ file, line: 1, character: 1 })
    expect(definition).toHaveLength(1)
    const hover = yield* service.hover({ file, line: 1, character: 1 })
    expect(hover).toEqual({ contents: "fake hover" })
  }),
)

it.live("reports a readable error for unknown extensions", () =>
  Effect.gen(function* () {
    const location = yield* Location.Service
    const service = yield* Lsp.Service
    const file = path.join(location.directory, "sample.unknown")
    yield* Effect.promise(() => fs.writeFile(file, "x"))
    const exit = yield* service.diagnostics({ file }).pipe(Effect.exit)
    expect(String(exit)).toContain("No language server handles")
  }),
)
