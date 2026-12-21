import { statModel } from "./model-normalization"

const CATALOG_URL = "https://models.opencode.ai/catalog.json"
const ZEN_MODELS_URL = "https://opencode.ai/zen/v1/models"
const STATS_PROVIDERS = ["opencode", "opencode-go"] as const
const cache: { value?: CatalogLabs; expiresAt?: number } = {}

type CatalogLabs = {
  offerings: ReadonlyMap<string, string>
  models: ReadonlyMap<string, string>
}

export type CatalogIdentity = CatalogLabs & { zen: string[] }

// A JSON-safe copy of a catalog identity, so a sync plan can carry one snapshot
// to every step of a run.
export type CatalogSnapshot = {
  offerings: [string, string][]
  models: [string, string][]
  zen: string[]
}

export function toCatalogSnapshot(identity: CatalogIdentity): CatalogSnapshot {
  return { offerings: [...identity.offerings], models: [...identity.models], zen: identity.zen }
}

export function fromCatalogSnapshot(snapshot: CatalogSnapshot): CatalogIdentity {
  return { offerings: new Map(snapshot.offerings), models: new Map(snapshot.models), zen: snapshot.zen }
}

export async function loadCatalogIdentity() {
  // Lab attribution can use a cached catalog. Each plan needs a fresh public listing.
  const [labs, zen] = await Promise.all([
    loadLabs(),
    fetch(ZEN_MODELS_URL, { signal: AbortSignal.timeout(10_000) })
      .then(async (response) => (response.ok ? publicZenModels(await response.json()) : undefined))
      .catch(() => undefined),
  ])
  return { catalog: labs.catalog && zen ? { ...labs.catalog, zen } : undefined, stale: labs.stale }
}

export function publicZenModels(value: unknown) {
  if (!record(value) || !Array.isArray(value.data) || !value.data.length) throw new Error("Invalid Zen model list")
  return value.data.map((entry: unknown) => {
    if (!record(entry) || typeof entry.id !== "string" || !entry.id.trim()) throw new Error("Invalid Zen model ID")
    return entry.id
  })
}

async function loadLabs() {
  if (cache.value && (cache.expiresAt ?? 0) > Date.now()) return { catalog: cache.value, stale: false }
  return fetch(CATALOG_URL, { signal: AbortSignal.timeout(10_000) })
    .then(async (response) => {
      if (!response.ok) throw new Error(`Model catalog returned ${response.status}`)
      return catalogIdentity(await response.json())
    })
    .then((value) => {
      cache.value = value
      cache.expiresAt = Date.now() + 5 * 60_000
      return { catalog: value, stale: false }
    })
    .catch(() => ({ catalog: cache.value, stale: true }))
}

export function catalogIdentity(value: unknown): CatalogLabs {
  if (!record(value) || !record(value.models) || !record(value.providers)) throw new Error("Invalid model catalog")
  const models = value.models
  const providers = value.providers

  const offerings = new Map<string, string>()
  const candidates = new Map<string, Set<string>>()
  STATS_PROVIDERS.forEach((providerID) => {
    const provider = providers[providerID]
    if (!record(provider) || !record(provider.models)) return
    Object.entries(provider.models).forEach(([modelID, model]) => {
      if (!record(model)) return
      const canonicalID =
        typeof model.canonical_model_id === "string"
          ? model.canonical_model_id
          : modelID in models
            ? modelID
            : `${providerID}/${modelID}` in models
              ? `${providerID}/${modelID}`
              : undefined
      if (!canonicalID || !(canonicalID in models)) return
      const [lab, ...parts] = canonicalID.split("/")
      if (!lab || parts.length === 0) return
      const canonicalModel = parts.join("/")
      offerings.set(`${providerID}/${modelID.toLowerCase()}`, lab)
      ;[modelID, canonicalModel].forEach((name) => {
        const normalized = statModel(name, undefined)
        candidates.set(normalized, (candidates.get(normalized) ?? new Set()).add(lab))
      })
    })
  })
  if (offerings.size === 0) throw new Error("Model catalog has no canonical OpenCode offerings")

  return {
    offerings,
    models: new Map(
      [...candidates.entries()].flatMap(([model, labs]) => (labs.size === 1 ? [[model, [...labs][0]!]] : [])),
    ),
  }
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}
