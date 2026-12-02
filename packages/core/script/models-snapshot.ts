import { gzipSync } from "node:zlib"
import type { BunPlugin } from "bun"
import { Effect, Schema } from "effect"
import { ModelsDev } from "../src/models-dev"

// A floor, not equality: guards against an error page or a truncated body
// that still parses as a small object.
const MINIMUM_PROVIDERS = 100
export const committedSnapshot = new URL("../src/models-dev/snapshot.txt", import.meta.url)

export async function fetchModelsSnapshot() {
  const source = process.env.OPENCODE_MODELS_URL || "https://models.opencode.ai"
  const url = `${source}${ModelsDev.catalogPath}`
  const response = await fetch(url, { signal: AbortSignal.timeout(30_000) })
  if (!response.ok) throw new Error(`${url} returned ${response.status} ${response.statusText}`)
  return validateModelsSnapshot(trim(await response.text()))
}

// Model fields opencode never reads. Dropping them keeps the bundled copy small; every
// other field, including ones models.dev adds later, is kept as published.
const UNUSED_MODEL_FIELDS = new Set([
  "description",
  "canonical_id",
  "knowledge",
  "last_updated",
  "deprecation_date",
  "open_weights",
  "metadata",
])

const Catalog = Schema.fromJsonString(
  Schema.Record(
    Schema.String,
    Schema.StructWithRest(
      Schema.Struct({ models: Schema.Record(Schema.String, Schema.Record(Schema.String, Schema.Unknown)) }),
      [Schema.Record(Schema.String, Schema.Unknown)],
    ),
  ),
)

function trim(text: string) {
  const catalog = Schema.decodeUnknownSync(Catalog)(text)
  return JSON.stringify(
    Object.fromEntries(
      Object.entries(catalog).map(([id, provider]) => [
        id,
        {
          ...provider,
          models: Object.fromEntries(
            Object.entries(provider.models).map(([modelID, model]) => [
              modelID,
              Object.fromEntries(Object.entries(model).filter(([key]) => !UNUSED_MODEL_FIELDS.has(key))),
            ]),
          ),
        },
      ]),
    ),
  )
}

async function validateModelsSnapshot(text: string) {
  const providers = (await Effect.runPromise(ModelsDev.decodeSnapshot(text))).length
  if (providers < MINIMUM_PROVIDERS)
    throw new Error(`models.dev catalog has ${providers} providers, expected at least ${MINIMUM_PROVIDERS}`)
  return { text, providers }
}

async function compile(text: string) {
  const [base, withSpeeds] = await Promise.all([
    Effect.runPromise(ModelsDev.decodeSnapshotForCompile(text, false)),
    Effect.runPromise(ModelsDev.decodeSnapshotForCompile(text, true)),
  ])
  const pack = (value: unknown) => gzipSync(JSON.stringify(value), { level: 9 }).toString("base64")
  const baseByProvider = new Map(
    base.snapshots.map((s) => [s.info.id, new Map(s.models.map((m) => [m.id, JSON.stringify(m)] as const))] as const),
  )
  const compiledSpeeds = Object.fromEntries(
    withSpeeds.snapshots.flatMap((snapshot) => {
      const baseModels = baseByProvider.get(snapshot.info.id)
      const entries = snapshot.models.map((m) => (baseModels?.get(m.id) === JSON.stringify(m) ? m.id : m))
      if (baseModels && entries.length === baseModels.size && entries.every((e) => typeof e === "string")) return []
      return [[snapshot.info.id, pack(entries)] as const]
    }),
  )
  const compiled: ModelsDev.CompiledSnapshot = {
    index: pack(base.snapshots.map(({ models: _, ...header }) => header)),
    base: Object.fromEntries(base.snapshots.map((s) => [s.info.id, pack(s.models)] as const)),
    speeds: compiledSpeeds,
    dateCosts: { base: base.dateCosts, speeds: withSpeeds.dateCosts },
  }
  return { compiled, providers: base.snapshots.length }
}

export async function compileModelsSnapshot(text: string): Promise<ModelsDev.CompiledSnapshot> {
  return (await compile(text)).compiled
}

export function compiledModelsSnapshotModule(compiled: ModelsDev.CompiledSnapshot) {
  return `export const bundled = ${JSON.stringify(compiled)}\n`
}

export async function bundledModelsSnapshot() {
  const file = process.env.OPENCODE_MODELS_SNAPSHOT
  const { compiled, providers } = await compile(await Bun.file(file ?? committedSnapshot).text())
  if (file) {
    if (providers < MINIMUM_PROVIDERS)
      throw new Error(`models.dev catalog has ${providers} providers, expected at least ${MINIMUM_PROVIDERS}`)
    console.log(`bundling models.dev catalog from ${file} (${providers} providers)`)
  }
  return compiled
}

export function modelsSnapshotPlugin(compiled: ModelsDev.CompiledSnapshot): BunPlugin {
  const contents = compiledModelsSnapshotModule(compiled)
  return {
    name: "opencode-models-snapshot",
    setup(build) {
      build.onLoad({ filter: /models-dev[/\\]bundled\.[jt]s$/ }, () => ({ contents, loader: "js" }))
    },
  }
}
