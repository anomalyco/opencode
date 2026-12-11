import { describe, expect, test } from "bun:test"
import path from "node:path"
import { Effect } from "effect"
import { ModelsDev } from "@opencode/core/models-dev"
import { Provider } from "@opencode/core/provider"
import { ProviderPackages } from "@opencode/core/provider-packages"
import { check } from "../script/provider-packages.js"

describe("Provider", () => {
  test("generated provider package registry matches @opencode/ai", async () => {
    expect(await check()).toEqual([])
  })

  test("derives kind, auth, URL ownership, and legacy aliases from ProviderPackages", () => {
    expect(ProviderPackages.serves("@opencode/ai/providers/google/interactions-images", "image")).toBe(true)
    expect(ProviderPackages.serves("@opencode/ai/providers/google/interactions-images", "chat")).toBe(false)
    expect(ProviderPackages.buildsOwnURL("@opencode/ai/providers/google-vertex/gemini")).toBe(true)
    expect(ProviderPackages.buildsOwnURL("@opencode/ai/providers/amazon-bedrock/mantle/responses")).toBe(false)
    expect(ProviderPackages.get("@opencode/ai/providers/google-vertex/transcriptions")?.auth).toBe("access-token")
    expect(ProviderPackages.usesAPIKeyAuth("@opencode/ai/providers/anthropic")).toBe(true)
    expect(ProviderPackages.usesAPIKeyAuth("@opencode/ai/providers/amazon-bedrock")).toBe(false)
    expect(ProviderPackages.usesAPIKeyAuth("@opencode/ai/providers/google-vertex/gemini")).toBe(false)
    expect(ProviderPackages.get("@opencode/ai/providers/openai-compatible-responses")?.api).toBe("responses")
    expect(ProviderPackages.load("@opencode-ai/ai/providers/openai")).toBeFunction()
    expect(ProviderPackages.usesAPIKeyAuth("@opencode/ai/providers/google/images")).toBe(false)
  })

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
    // Core keeps loading removed hyphenated paths mapped onto their replacement entrypoints.
    const legacy = ["@opencode/ai/providers/openai-compatible-responses"]

    expect(packages.filter((specifier) => !Provider.builtinPackages.has(specifier))).toEqual([])
    expect(Array.from(Provider.builtinPackages).toSorted()).toEqual([...packages, ...legacy].toSorted())
    for (const specifier of [...packages, ...legacy]) {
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
})
