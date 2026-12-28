import { expect, test } from "bun:test"
import { Effect } from "effect"
import path from "node:path"
import type { Api } from "../src/api.js"
import { ai, type LanguageModel } from "../src/effect.js"
import { compileRequest } from "../src/testing.js"
import {
  alibaba,
  amazonBedrock,
  anthropic,
  azure,
  baseten,
  byteplus,
  cerebras,
  cloudflareAIGateway,
  cloudflareWorkersAI,
  cohere,
  deepinfra,
  deepseek,
  digitalocean,
  elevenlabs,
  fireworks,
  google,
  googleVertex,
  groq,
  meta,
  minimax,
  mistral,
  moonshot,
  openai,
  opencode,
  openrouter,
  togetherai,
  typesafeAI,
  venice,
  vercelAIGateway,
  volcengine,
  xai,
  zai,
  zaiCodingPlan,
} from "../src/providers.js"
import { isRecord } from "../src/utils/record.js"

const ACCESSORS = {
  language: "model",
  image: "image",
  video: "video",
  speech: "speech",
  transcription: "transcription",
  embedding: "embedding",
  decision: "decision",
} as const satisfies Record<Api.Kind, string>

type Accessor = (id: string) => { readonly api: { readonly name: string } }
type ApiEntry = { readonly name: string; readonly kind: Api.Kind }
type BundledProvider = {
  readonly apis: Readonly<Record<string, ApiEntry | ReadonlyArray<ApiEntry> | undefined>>
  readonly models: ReadonlyArray<string>
} & Partial<Record<(typeof ACCESSORS)[Api.Kind], Accessor>>

const noKey = { apiKey: false as const }

const providers: Readonly<Record<string, BundledProvider>> = {
  alibaba: alibaba({ ...noKey, region: "ap-southeast-1" }),
  "amazon-bedrock": amazonBedrock({ ...noKey, region: "us-east-1" }),
  anthropic: anthropic(noKey),
  azure: azure({ ...noKey, resourceName: "test" }),
  baseten: baseten(noKey),
  byteplus: byteplus(noKey),
  cerebras: cerebras(noKey),
  "cloudflare-ai-gateway": cloudflareAIGateway({ ...noKey, accountId: "test" }),
  "cloudflare-workers-ai": cloudflareWorkersAI({ ...noKey, accountId: "test" }),
  cohere: cohere(noKey),
  deepinfra: deepinfra(noKey),
  deepseek: deepseek(noKey),
  digitalocean: digitalocean(noKey),
  elevenlabs: elevenlabs(noKey),
  fireworks: fireworks(noKey),
  google: google(noKey),
  "google-vertex": googleVertex({ ...noKey, project: "test", location: "global" }),
  groq: groq(noKey),
  meta: meta(noKey),
  minimax: minimax(noKey),
  mistral: mistral(noKey),
  moonshot: moonshot(noKey),
  openai: openai(noKey),
  opencode: opencode(noKey),
  openrouter: openrouter(noKey),
  togetherai: togetherai(noKey),
  "typesafe-ai": typesafeAI(noKey),
  venice: venice(noKey),
  "vercel-ai-gateway": vercelAIGateway(noKey),
  volcengine: volcengine(noKey),
  xai: xai(noKey),
  zai: zai(noKey),
  "zai-coding-plan": zaiCodingPlan(noKey),
}

const catalogDir = path.join(import.meta.dir, "../src/providers/catalog")

test("every bundled catalog JSON is valid, wired to a provider, and resolves cleanly", async () => {
  const files = (await Array.fromAsync(new Bun.Glob("*.json").scan(catalogDir))).sort()
  for (const file of files) expect(file).toMatch(/^[a-z0-9-]+\.json$/)
  expect(files).toEqual(
    Object.keys(providers)
      .map((name) => `${name}.json`)
      .sort(),
  )

  for (const [name, provider] of Object.entries(providers)) {
    const raw: unknown = await Bun.file(path.join(catalogDir, `${name}.json`)).json()
    if (!isRecord(raw)) throw new Error(`${name}.json must be a JSON object`)
    const entries = Object.entries(raw)
    expect(entries.length, `${name}.json is empty`).toBeGreaterThan(0)

    const registered = new Map(
      Object.values(provider.apis)
        .flatMap((value) => Array<ApiEntry>().concat(value ?? []))
        .map((api) => [api.name, api.kind] as const),
    )

    const expected = new Set<string>()
    for (const [apiName, group] of entries) {
      if (!isRecord(group)) throw new Error(`${name}.json:${apiName} must be a JSON object`)
      const kind = registered.get(apiName)
      if (kind === undefined) throw new Error(`${name} does not register catalog API "${apiName}"`)
      const accessor = ACCESSORS[kind]
      const resolve = provider[accessor]
      if (resolve === undefined) throw new Error(`${name} is missing accessor "${accessor}" for "${apiName}"`)
      for (const modelID of Object.keys(group)) {
        expected.add(modelID)
        expect(resolve(modelID).api.name, `${name}.${accessor}(${modelID})`).toBe(apiName)
      }
    }

    expect(new Set(provider.models).size, `${name}.models has duplicates`).toBe(provider.models.length)
    expect([...provider.models].sort(), `${name}.models mismatch`).toEqual([...expected].sort())
  }
})

test("every bundled catalog language model compiles with portable reasoning levels", async () => {
  const levels = ["none", "medium", "high", "max"] as const
  let compiled = 0
  for (const [name, provider] of Object.entries(providers)) {
    const resolve = provider.model
    if (resolve === undefined) continue
    const raw: unknown = await Bun.file(path.join(catalogDir, `${name}.json`)).json()
    if (!isRecord(raw)) continue
    const languageApis = new Set(
      Object.values(provider.apis)
        .flatMap((value) => Array<ApiEntry>().concat(value ?? []))
        .filter((api) => api.kind === "language")
        .map((api) => api.name),
    )
    for (const [apiName, group] of Object.entries(raw)) {
      if (!languageApis.has(apiName) || !isRecord(group)) continue
      for (const modelID of Object.keys(group)) {
        const model = resolve(modelID) as LanguageModel
        for (const reasoning of levels) {
          const result = await Effect.runPromise(compileRequest(ai.request({ model, prompt: "Hello", reasoning })))
          expect(result.body, `${name}/${apiName}/${modelID} (${reasoning})`).toBeDefined()
          compiled++
        }
      }
    }
  }
  expect(compiled).toBeGreaterThan(0)
})
