export * as AcpProvider from "./provider.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schema, Stream } from "effect"
import { HiveHarness } from "../../../hive/harness.js"
import { Model } from "../../../model.js"
import { Provider } from "../../../provider.js"

export const PACKAGE = "@opencode/acp"

// The harnesses we found and their models, kept between starts so opencode can list them without running anything
const Catalog = Schema.Array(
  Schema.Struct({
    id: Schema.String,
    models: Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.String })),
  }),
)
type Catalog = typeof Catalog.Type
const CATALOG_KEY = "harnesses"

const toCatalog = (harnesses: ReadonlyArray<{ id: string; found: boolean; models: Catalog[number]["models"] }>): Catalog =>
  harnesses.filter((harness) => harness.found).map((harness) => ({ id: harness.id, models: harness.models }))

export const register = Effect.fn("AcpProvider.register")(function* (ctx: Context, harnesses: HiveHarness.Interface) {
  const saved = Schema.decodeUnknownOption(Catalog)(yield* ctx.storage.get(CATALOG_KEY))
  const current = { catalog: Option.getOrElse(saved, (): Catalog => []) }

  yield* ctx.provider.transform((editor) => {
    for (const entry of current.catalog) {
      const providerID = Provider.ID.make(HiveHarness.providerID(entry.id))
      editor.add({
        info: {
          id: providerID,
          name: HiveHarness.displayName(entry.id),
          activation: "auto",
          package: Provider.aisdk(PACKAGE),
        },
        models: entry.models.map((model) => toModel(providerID, model)),
      })
    }
  })

  const sync = Effect.gen(function* () {
    const next = toCatalog(yield* harnesses.list())
    if (JSON.stringify(next) === JSON.stringify(current.catalog)) return
    current.catalog = next
    yield* ctx.storage.set(CATALOG_KEY, current.catalog)
    yield* ctx.provider.reload()
  })
  // Probing starts harness processes, so it must not hold up opencode's start.
  yield* sync.pipe(Effect.forkScoped)
  yield* harnesses.changes.pipe(Stream.runForEach(() => sync), Effect.forkScoped)
})

function toModel(providerID: Provider.ID, model: Catalog[number]["models"][number]): Model.Info {
  return {
    ...Model.Info.default(providerID, Model.ID.make(model.id)),
    name: model.name,
    // The harness owns its limits and prices. 0 means unknown in OpenCode.
    limit: { context: 200_000, output: 0 },
    capabilities: { tools: true, input: ["text"], output: ["text"] },
  }
}
