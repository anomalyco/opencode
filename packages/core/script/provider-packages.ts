#!/usr/bin/env bun
/**
 * Writes `src/provider-packages.generated.ts` by introspecting every `@opencode/ai/providers/*`
 * entrypoint that exports `model()`.
 *
 *   bun script/provider-packages.ts          writes it
 *   bun script/provider-packages.ts --check  exits non-zero when the generated file is out of date
 */
import path from "node:path"

export type ModelKind = "chat" | "image" | "video" | "decision" | "embedding" | "speech" | "transcription"
export type AuthKind = "api-key" | "auth-token" | "access-token" | "sigv4"
export type UrlBehavior = "static" | "requires-base-url" | "builds-own-url"

export interface GeneratedSpec {
  readonly specifier: string
  readonly provider: string
  readonly api: string
  readonly kind: ModelKind
  readonly auth: AuthKind
  readonly url: UrlBehavior
  readonly idFromSettings: boolean
}

const coreRoot = path.join(import.meta.dir, "..")
const aiRoot = path.join(coreRoot, "..", "ai")
export const outputPath = path.join(coreRoot, "src", "provider-packages.generated.ts")

// Minimal non-credential host settings so provider factories that build their own URL can construct a model for probing.
function hostSettings(specifier: string): Record<string, unknown> {
  const provider = specifier.split("/")[3]
  if (provider === "alibaba") return { region: "eu-central-1", workspaceID: "llm-probe" }
  if (provider === "amazon-bedrock") return { region: "us-east-1" }
  if (provider === "anthropic-compatible") return { baseURL: "https://probe.test/v1" }
  if (provider === "azure") return { resourceName: "probe-resource" }
  if (provider === "cloudflare-ai-gateway" || provider === "cloudflare-workers-ai")
    return { accountId: "probe-account", gatewayId: "probe-gateway" }
  if (provider?.startsWith("google-vertex")) return { project: "probe-project", location: "us-central1" }
  if (provider?.startsWith("openai-compatible")) return { baseURL: "https://probe.test/v1" }
  return {}
}

function attempt<A>(fn: () => A): { readonly ok: true; readonly value: A } | { readonly ok: false; readonly error: string } {
  try {
    return { ok: true, value: fn() }
  } catch (error) {
    return { ok: false, error: error instanceof Error ? error.message : String(error) }
  }
}

const WAV = "data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA="

export async function generate(): Promise<string> {
  const { AI } = await import(path.join(aiRoot, "src", "index.ts"))
  const manifest = (await Bun.file(path.join(aiRoot, "package.json")).json()) as {
    readonly exports: Record<string, string>
  }

  async function probeRequest(model: unknown) {
    let captured: { readonly url: string; readonly headers: Record<string, string> } | undefined
    const client = AI.make({
      fetch: (async (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
        const request = input instanceof Request ? input : new Request(String(input), init)
        captured = { url: request.url, headers: Object.fromEntries(request.headers.entries()) }
        return new Response("{}", { status: 400, headers: { "content-type": "application/json" } })
      }) as typeof globalThis.fetch,
    })
    const kind = (model as { readonly kind?: string }).kind
    try {
      if (kind === "image") await client.image.generate({ model, prompt: "p" } as never)
      else if (kind === "embedding") await client.embedding.generate({ model, values: ["p"] } as never)
      else if (kind === "video") await client.video.generate({ model, prompt: "p" } as never)
      else if (kind === "speech") await client.speech.generate({ model, text: "p", voice: "alloy" } as never)
      else if (kind === "transcription") await client.transcription.generate({ model, audio: WAV } as never)
      else if (kind === "decision")
        await client.decision.generate({
          model,
          input: "p",
          questions: [{ name: "q", type: "predicate", instructions: "q" }],
        } as never)
      else await client.generate({ model, prompt: "p" } as never)
    } catch (error) {
      if (!captured) return { ok: false as const, error: error instanceof Error ? error.message : String(error) }
    } finally {
      await client.dispose()
    }
    return captured ? { ok: true as const, ...captured } : { ok: false as const, error: "no-request" }
  }

  const keys = Object.keys(manifest.exports)
    .filter((key) => key.startsWith("./providers/"))
    .sort()

  const rows: GeneratedSpec[] = []
  for (const key of keys) {
    const specifier = `@opencode/ai${key.slice(1)}`
    const mod = (await import(path.join(aiRoot, manifest.exports[key]))) as {
      readonly model?: (modelID: string, settings?: Record<string, unknown>) => {
        readonly kind: string
        readonly provider: string
        readonly api?: { readonly name?: string; readonly baseURL?: unknown }
      }
    }
    if (typeof mod.model !== "function") continue
    const buildModel = mod.model
    const host = hostSettings(specifier)

    // Probe kind, provider ID, API name, and whether `provider` setting overrides the provider ID.
    const initial = buildModel("probe-model", host)
    const kind: ModelKind = initial.kind === "language" ? "chat" : (initial.kind as ModelKind)
    const modelID = kind === "transcription" ? "gemini-3.5-transcribe" : "probe-model"
    const provider = String(initial.provider)
    const api = initial.api?.name ?? ""
    const withCustomHost = attempt(() => buildModel(modelID, { ...host, provider: "custom-probe" }))
    const idFromSettings = withCustomHost.ok && String(withCustomHost.value.provider) === "custom-probe"

    const url = await probeUrlBehavior(buildModel, modelID, probeRequest)
    const auth = await probeAuthKind(buildModel, modelID, host, probeRequest)

    rows.push({ specifier, provider, api, kind, auth, url, idFromSettings })
  }

  return format(rows)
}

type ProbeModel = (
  modelID: string,
  settings?: Record<string, unknown>,
) => {
  readonly kind: string
  readonly provider: string
  readonly api?: { readonly name?: string; readonly baseURL?: unknown }
}

type ProbeResult =
  | { readonly ok: true; readonly url: string; readonly headers: Record<string, string> }
  | { readonly ok: false; readonly error: string }

async function probeUrlBehavior(
  buildModel: ProbeModel,
  modelID: string,
  probeRequest: (model: unknown) => Promise<ProbeResult>,
): Promise<UrlBehavior> {
  const empty = attempt(() => buildModel(modelID, {}))
  const emptyBaseURL = empty.ok ? empty.value.api?.baseURL : undefined
  if (typeof emptyBaseURL === "string") {
    const altRegion = attempt(() => buildModel(modelID, { region: "eu-west-1" }))
    const altURL = altRegion.ok ? altRegion.value.api?.baseURL : undefined
    return typeof altURL === "string" && altURL !== emptyBaseURL ? "builds-own-url" : "static"
  }
  const err = empty.ok ? await probeRequest(empty.value) : { ok: false as const, error: empty.error }
  return !err.ok && err.error.includes("require a baseURL") ? "requires-base-url" : "builds-own-url"
}

async function probeAuthKind(
  buildModel: ProbeModel,
  modelID: string,
  host: Record<string, unknown>,
  probeRequest: (model: unknown) => Promise<ProbeResult>,
): Promise<AuthKind> {
  const sigv4 = attempt(() => buildModel(modelID, { ...host, auth: "sigv4", apiKey: "probe-key" }))
  const sigv4Res = sigv4.ok ? await probeRequest(sigv4.value) : { ok: false as const, error: sigv4.error }
  if (!sigv4Res.ok && sigv4Res.error.includes("SigV4 auth does not accept apiKey")) return "sigv4"
  const acc = attempt(() => buildModel(modelID, { ...host, accessToken: "probe-access-tok" }))
  const accRes = acc.ok ? await probeRequest(acc.value) : { ok: false as const, error: acc.error }
  if (accRes.ok && accRes.headers.authorization === "Bearer probe-access-tok") return "access-token"
  const tok = attempt(() => buildModel(modelID, { ...host, authToken: "probe-auth-tok" }))
  const tokRes = tok.ok ? await probeRequest(tok.value) : { ok: false as const, error: tok.error }
  if (tokRes.ok && tokRes.headers.authorization === "Bearer probe-auth-tok") return "auth-token"
  return "api-key"
}

function format(rows: readonly GeneratedSpec[]): string {
  const lines = [
    "// Generated by `bun script/provider-packages.ts` from `@opencode/ai`. Do not edit by hand.",
    "",
    'export type ModelKind = "chat" | "image" | "video" | "decision" | "embedding" | "speech" | "transcription"',
    'export type AuthKind = "api-key" | "auth-token" | "access-token" | "sigv4"',
    'export type UrlBehavior = "static" | "requires-base-url" | "builds-own-url"',
    "",
    "export interface GeneratedProviderPackage {",
    "  readonly load: () => Promise<unknown>",
    "  readonly provider: string",
    "  readonly api: string",
    "  readonly kind: ModelKind",
    "  readonly auth: AuthKind",
    "  readonly url: UrlBehavior",
    "  readonly idFromSettings: boolean",
    "}",
    "",
    "export const GENERATED_PROVIDER_PACKAGES: Readonly<Record<string, GeneratedProviderPackage>> = {",
  ]
  for (const row of rows) {
    lines.push(`  ${JSON.stringify(row.specifier)}: {`)
    lines.push(`    load: () => import(${JSON.stringify(row.specifier)}),`)
    lines.push(`    provider: ${JSON.stringify(row.provider)},`)
    lines.push(`    api: ${JSON.stringify(row.api)},`)
    lines.push(`    kind: ${JSON.stringify(row.kind)},`)
    lines.push(`    auth: ${JSON.stringify(row.auth)},`)
    lines.push(`    url: ${JSON.stringify(row.url)},`)
    lines.push(`    idFromSettings: ${row.idFromSettings},`)
    lines.push("  },")
  }
  lines.push("}", "")
  return lines.join("\n")
}

export async function check(): Promise<readonly string[]> {
  const expected = await generate()
  const actual = await Bun.file(outputPath)
    .text()
    .catch(() => undefined)
  if (actual === expected) return []
  return ["packages/core/src/provider-packages.generated.ts is out of date; run `bun run --cwd packages/core script/provider-packages.ts`"]
}

if (import.meta.main) {
  if (!process.argv.includes("--check")) {
    await Bun.write(outputPath, await generate())
  }
  const problems = await check()
  for (const problem of problems) console.error(problem)
  if (problems.length > 0) process.exit(1)
}