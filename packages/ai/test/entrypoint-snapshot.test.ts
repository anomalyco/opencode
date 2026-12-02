import { describe, expect } from "bun:test"
import { Effect } from "effect"
import pkg from "../package.json"
import { ai, LanguageModel, ToolDefinition } from "../src/effect.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"

// Every package path a provider exposes. Ports must leave these snapshots unchanged: same route ids, metadata key,
// URL, non-auth headers and body bytes.
const entrypoints = Object.keys(pkg.exports).filter((path) => path.startsWith("./providers/"))

// Fixed settings so no snapshot depends on the environment (regions, projects, ambient keys).
const settings = (path: string): Record<string, unknown> => {
  const provider = path.split("/")[2]
  if (provider === "alibaba") return { apiKey: "fixture-key", region: "eu-central-1", workspaceID: "llm-fixture" }
  if (provider === "amazon-bedrock") return { apiKey: "fixture-key", region: "us-east-1" }
  if (provider === "anthropic-compatible") return { apiKey: "fixture-key", baseURL: "https://anthropic.test/v1" }
  if (provider === "azure") return { apiKey: "fixture-key", resourceName: "fixture-resource" }
  if (provider === "cloudflare-ai-gateway" || provider === "cloudflare-workers-ai")
    return { apiKey: "fixture-key", accountId: "fixture-account", gatewayId: "fixture-gateway" }
  if (provider === "google-vertex" || provider === "google-vertex-messages")
    return { accessToken: "fixture-token", project: "fixture-project", location: "us-central1" }
  if (provider?.startsWith("openai-compatible")) return { apiKey: "fixture-key", baseURL: "https://compatible.test/v1" }
  return { apiKey: "fixture-key" }
}

// Auth modes the default settings above don't reach, keyed by a label appended to the package path.
const variants: ReadonlyArray<readonly [path: string, label: string, settings: Record<string, unknown>]> = [
  [
    "./providers/amazon-bedrock",
    "sigv4",
    {
      auth: "sigv4",
      region: "us-east-1",
      credentials: { region: "us-east-1", accessKeyId: "fixture-access-key", secretAccessKey: "fixture-secret" },
    },
  ],
  ["./providers/google-vertex", "api key", { apiKey: "fixture-key" }],
]

const request = (model: LanguageModel) =>
  ai.request({
    model,
    system: "You are a concise assistant.",
    prompt: "What is the weather in Paris?",
    tools: [
      ToolDefinition.make({
        name: "get_weather",
        description: "Get the current weather for a city",
        inputSchema: {
          type: "object",
          properties: { city: { type: "string" } },
          required: ["city"],
          additionalProperties: false,
        },
      }),
    ],
    cache: "auto",
    affinity: "snapshot-session",
  })

const load = async (path: string, input = settings(path)) => {
  const module: { readonly model?: (modelID: string, settings: Record<string, unknown>) => unknown } = await import(
    `@opencode/ai${path.slice(1)}`
  )
  return module.model?.("test-model", input)
}

const snapshot = (model: LanguageModel) =>
  Effect.gen(function* () {
    const compiled = yield* compileRequest(request(model))
    return {
      route: compiled.route,
      protocol: compiled.protocol,
      providerMetadataKey: model.route.providerMetadataKey,
      transport: compiled.metadata.transport,
      url: compiled.url,
      headers: compiled.headers,
      authHeaders: compiled.authHeaders,
      // The JSON that goes on the wire: keys left undefined by the protocol are not sent.
      body: JSON.parse(JSON.stringify(compiled.body)),
    }
  })

describe("provider entrypoint requests", () => {
  it.effect("covers every provider entrypoint", () =>
    Effect.gen(function* () {
      const kinds = yield* Effect.promise(() =>
        Promise.all(
          entrypoints.map(async (path) => {
            const model = await load(path)
            return [path, model === undefined ? "none" : (model as object).constructor.name] as const
          }),
        ),
      )
      expect(Object.fromEntries(kinds)).toMatchSnapshot()
    }),
  )

  for (const path of entrypoints) {
    it.effect(path, () =>
      Effect.gen(function* () {
        const model = yield* Effect.promise(() => load(path))
        if (!(model instanceof LanguageModel)) return
        expect(yield* snapshot(model)).toMatchSnapshot()
      }),
    )
  }

  for (const [path, label, input] of variants) {
    it.effect(`${path} (${label})`, () =>
      Effect.gen(function* () {
        const model = yield* Effect.promise(() => load(path, input))
        if (!(model instanceof LanguageModel)) throw new Error(`${path} did not build a language model`)
        expect(yield* snapshot(model)).toMatchSnapshot()
      }),
    )
  }
})
