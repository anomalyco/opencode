import { describe, expect, test } from "bun:test"
import path from "node:path"
import { Effect, Layer } from "effect"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/core/credential"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Integration } from "@opencode/core/integration"
import { Location } from "@opencode/core/location"
import { ModelsDev } from "@opencode/core/models-dev"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "./fixture/location"
import { testEffect } from "./lib/effect"

const snapshotLocation = makeLocationNode({
  service: Location.Service,
  layer: Layer.succeed(
    Location.Service,
    Location.Service.of(location(Location.Ref.make({ directory: AbsolutePath.make("/tmp/provider-snapshot-test") }))),
  ),
  deps: [],
})

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Provider.node, Integration.node, Credential.node, Bus.node]), [
    Location.node.replace(snapshotLocation),
  ]),
)

describe("Provider", () => {
  test("bundles every native provider entrypoint that exports model()", async () => {
    const manifest = await Bun.file(path.join(import.meta.dir, "../../ai/package.json")).json()
    const entrypoints = await Promise.all(
      Object.keys(manifest.exports)
        .filter((key) => key.startsWith("./providers/"))
        .map(async (key) => {
          const specifier = `@opencode/ai${key.slice(1)}`
          const module = await import(specifier)
          return typeof module.model === "function" ? specifier : undefined
        }),
    )
    const packages = entrypoints.filter((specifier) => specifier !== undefined).toSorted()

    expect(packages.filter((specifier) => !Provider.builtinPackages.has(specifier))).toEqual([])
    expect(Array.from(Provider.builtinPackages).toSorted()).toEqual(packages)
    for (const specifier of packages) {
      const loaded = await Effect.runPromise(Provider.loadPackage(specifier))
      expect(loaded.model).toBeFunction()
    }
  })

  test("loads every @opencode/ai entrypoint the bundled models.dev snapshot names", async () => {
    const manifest = await Bun.file(path.join(import.meta.dir, "../../ai/package.json")).json()
    const snapshot: Record<
      string,
      { models?: Record<string, { api?: Record<string, { sdk?: { opencodeai?: string } }> }> }
    > = await Bun.file(path.join(import.meta.dir, "../src/models-dev/snapshot.txt")).json()
    const specifiers = new Set(
      Object.values(snapshot)
        .flatMap((provider) => Object.values(provider.models ?? {}))
        // A transcription model's `transcriptions` API names the entrypoint its caller loads, not a Provider package.
        .flatMap((model) =>
          Object.entries(model.api ?? {}).flatMap(([name, api]) => (name === "transcriptions" ? [] : [api])),
        )
        .map((api) => api.sdk?.opencodeai)
        .filter((specifier): specifier is string => specifier?.startsWith("@opencode/ai/") === true),
    )
    // `@opencode/ai` exports no protocol entrypoints, so Core skips the APIs that name them.
    const protocolOnly = new Set(["@opencode/ai/protocols/openai-decisions"])

    expect(
      [...specifiers].filter(
        (specifier) =>
          !protocolOnly.has(specifier) && !(`.${specifier.slice("@opencode/ai".length)}` in manifest.exports),
      ),
    ).toEqual([])
    expect([...specifiers].filter((specifier) => !Provider.builtinPackages.has(specifier)).toSorted()).toEqual(
      [...protocolOnly].filter((specifier) => specifiers.has(specifier)),
    )
  })

  test("keeps loading the hyphenated provider paths existing configs reference", async () => {
    for (const name of ["google-vertex-messages", "openai-compatible-responses"]) {
      const specifier = `@opencode/ai/providers/${name}`
      expect(Provider.builtinPackages.has(specifier)).toBe(true)
      const loaded = await Effect.runPromise(Provider.loadPackage(specifier))
      expect(loaded.model).toBeFunction()
    }
  })

  test("lets either SAP AI Core package build its own URL instead of using the catalog template", async () => {
    const catalog = await Bun.file(path.join(import.meta.dir, "plugin/fixtures/models-dev-reasoning.json")).text()
    const snapshots = await Effect.runPromise(ModelsDev.decodeSnapshot(catalog))
    const sap = snapshots.find((item) => item.info.id === "sap-ai-core")
    if (!sap) throw new Error("Missing SAP AI Core catalog entry")
    expect(sap.info.settings?.baseURL).toBeUndefined()
    for (const [id, packageName] of [
      ["gemini-2.5-flash", "@jerome-benoit/sap-ai-provider-v2"],
      ["amazon--nova-lite", "@jerome-benoit/sap-ai-provider"],
    ]) {
      const model = sap.models.find((item) => item.id === id)
      if (!model) throw new Error(`Missing SAP AI Core model ${id}`)
      expect(model.package ?? sap.info.package).toBe(Provider.aisdk(packageName))
      expect(model.settings?.baseURL).toBeUndefined()
    }
  })

  test("passes flat settings to native packages without Core settings", () => {
    expect(
      Provider.nativeSettings({
        apiKey: "secret",
        reasoningEffort: "high",
        chunkTimeout: 1000,
        compaction: { type: "native" },
        cache: { ttl: "1h" },
        encoding: "gzip",
        transport: "websocket",
      }),
    ).toEqual({
      apiKey: "secret",
      reasoningEffort: "high",
    })
  })

  test("inherits shared and loose settings without provider-only policies", () => {
    expect(
      Provider.modelSettings({
        timeout: 60_000,
        chunkTimeout: 30_000,
        transport: "websocket",
        compaction: { type: "native" },
        reasoningEffort: "high",
      }),
    ).toEqual({
      compaction: { type: "native" },
      reasoningEffort: "high",
    })
  })

  it.effect("memoizes snapshot() and invalidates on credential add, switch, status, and remove", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const integrations = yield* Integration.Service
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("acme")
      const providerID = Provider.ID.make("acme")

      yield* integrations.transform((editor) => {
        editor.update(integrationID, (item) => {
          item.name = "Acme"
        })
      })
      yield* providers.transform((editor) => {
        editor.update(providerID, (item) => {
          item.name = "Acme"
          item.integrationID = integrationID
        })
      })

      const empty = yield* providers.snapshot()
      expect(empty.available).toHaveLength(0)
      expect(yield* providers.snapshot()).toBe(empty)

      const first = yield* credentials.create({
        integrationID,
        label: "First",
        value: Credential.Key.make({ type: "key", key: "k1" }),
      })
      const connected = yield* providers.snapshot()
      expect(connected).not.toBe(empty)
      expect(connected.available.map((item) => item.provider.id)).toEqual([providerID])
      expect(yield* providers.snapshot()).toBe(connected)

      // Status updates change Integration.list() without changing Provider availability.
      const list = yield* integrations.list()
      yield* integrations.connection.status({
        integrationID,
        connection: list[0]!.connections[0]!,
        status: { status: "needs_auth", message: "Sign in again" },
      })
      expect(yield* providers.snapshot()).toBe(connected)

      // Switching credentials hides a provider bound to the previous sourceConnection.
      yield* providers.transform((editor) => {
        const current = editor.get(providerID)!
        editor.add({
          info: current.provider,
          models: [],
          sourceConnection: { type: "credential", id: first.id, label: "First", method: "key" },
        })
      })
      const bound = yield* providers.snapshot()
      expect(bound.available.map((item) => item.provider.id)).toEqual([providerID])

      const second = yield* credentials.create({
        integrationID,
        label: "Second",
        value: Credential.Key.make({ type: "key", key: "k2" }),
      })
      const switched = yield* providers.snapshot()
      expect(switched).not.toBe(bound)
      expect(switched.available).toHaveLength(0)

      yield* credentials.activate(first.id)
      const restored = yield* providers.snapshot()
      expect(restored.available.map((item) => item.provider.id)).toEqual([providerID])

      yield* credentials.remove(first.id)
      yield* credentials.remove(second.id)
      const removed = yield* providers.snapshot()
      expect(removed.available).toHaveLength(0)
    }),
  )
})
