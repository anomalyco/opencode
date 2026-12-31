export * as FlagResolve from "./resolve.js"

import { Context, Record } from "effect"
import { ConfigFlag } from "@opencode/schema/config/flag"
import type { Document, Entry } from "@opencode/schema/config"
import { Wildcard } from "../util/wildcard.js"

export interface State {
  readonly enabled: boolean
  /** Where `enabled` came from, highest priority first. */
  readonly source: "env" | "config" | "default"
}

/**
 * `OPENCODE_FLAGS`, a comma-separated list such as `artifacts,-media_blob`; a leading `-` turns a flag off, and
 * `all` enables all flags except opt-in-only flags and any disabled in the same list, as in `all,-media_blob`.
 */
export const Overrides = Context.Reference<string | undefined>("@opencode/Flag/Overrides", {
  defaultValue: () => process.env.OPENCODE_FLAGS,
})

// Any other channel, such as a release or a branch preview build, keeps flags off so none turns on by accident.
const onByDefault = (channel: string) => channel === "local" || channel === "dev"

const latest = (entries: readonly Entry[], key: ConfigFlag.Key | "all_flags") =>
  entries.findLast(
    (entry): entry is Document => entry.type === "document" && entry.info.experimental?.[key] !== undefined,
  )?.info.experimental?.[key]

/**
 * Resolves every flag: `OPENCODE_FLAGS` (`key` or `-key`, then `all`), then `experimental.<key>` from the highest-priority
 * document that sets that key, then `all_flags: true` from the highest-priority document that sets `all_flags`, so global
 * settings survive a project's own `experimental` block, then on for local and dev builds (every build for `defaultOn`
 * flags). `all_flags: false` falls through rather than turning flags off.
 * Opt-in-only flags skip both wildcards and default to off on every channel. Local-only flags are off outside local and
 * dev builds, whatever the environment or config say.
 * A remote kill switch belongs above `OPENCODE_FLAGS` here.
 */
export function resolve(input: {
  readonly entries: readonly Entry[]
  readonly channel: string
  readonly overrides?: string
}) {
  const env = new Map(
    (input.overrides ?? "")
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean)
      .map((item): [string, boolean] => (item.startsWith("-") ? [item.slice(1), false] : [item, true])),
  )
  const all = env.get(ConfigFlag.wildcard) === true
  const allFlags = latest(input.entries, "all_flags") === true
  return Record.map(ConfigFlag.registry, (_, key): State => {
    if (ConfigFlag.localOnly.has(key) && !onByDefault(input.channel)) return { enabled: false, source: "default" }
    const optInOnly = ConfigFlag.optInOnly.has(key)
    const override = env.get(key) ?? (all && !optInOnly ? true : undefined)
    const value = latest(input.entries, key)
    // A per-model `full_codemode` map keeps the flag on; `fullCodeMode` decides which models use it.
    const configured = (typeof value === "object" ? true : value) ?? (allFlags && !optInOnly ? true : undefined)
    const [enabled, source]: [boolean, State["source"]] =
      override !== undefined
        ? [override, "env"]
        : configured !== undefined
          ? [configured, "config"]
          : [!optInOnly && (ConfigFlag.defaultOn.has(key) || onByDefault(input.channel)), "default"]
    return { enabled, source }
  })
}

export interface ModelTarget {
  readonly providerID: string
  readonly id: string
  readonly modelID?: string
  readonly family?: string
}

// Release allowlist: catalogued models match `family` alone; custom providers without `family` (e.g. LiteLLM, vLLM)
// fall back to `id` (covering glued versions like `glm5.3`/`deepseekv4.1`, `opus`/`sonnet`/`haiku`/`fable<n>`, and `k3+`).
// Both patterns run on lowercased text with every non-alphanumeric run collapsed to "-".
const fullCodeModeAllowlist = [
  {
    family: "claude",
    id: /(?:^|-)(?:claude(?=-|\d|$)|(?:opus|sonnet|haiku)(?=-|$)|fable-?\d)/,
    legacy: /(?:^|-)(?:claude|opus|sonnet|haiku)-?(?:[1-3](?!\d)|instant)/,
  },
  {
    family: "gpt",
    id: /(?:^|-)gpt(?=-|\d|$)/,
    legacy: /(?:^|-)(?:(?:chat)?gpt-?[1-4](?!\d)|(?:oss|4o)(?=-|$))/,
  },
  {
    family: "kimi",
    id: /(?:^|-)(?:kimi(?=-|k\d|$)|k[3-9](?=-|p\d|$))/,
    legacy: /(?:^|-)(?:kimi-?)?k[12]/,
  },
  {
    family: "minimax",
    id: /(?:^|-)minimax(?=-|m\d|$)/,
    legacy: /(?:^|-)(?:minimax-?)?m-?[12]/,
  },
  {
    family: "glm",
    id: /(?:^|-)glm(?=-|\d|$)/,
    legacy: /(?:^|-)glm-?[1-4](?!\d)/,
  },
  {
    family: "deepseek",
    id: /(?:^|-)deepseek(?=-|[vr]\d|$)/,
    legacy: /(?:^|-)(?:deepseek-?(?:v?[1-3](?!\d)|(?:chat|reasoner)(?=-|$))|r1)/,
  },
]

/**
 * Whether `full_codemode` is on for `model`. `OPENCODE_FLAGS` and explicit boolean config win; a per-model glob map
 * uses last-match-wins (like permissions); unmatched models default to on in local and dev builds and to the supported
 * model families in releases.
 */
export function fullCodeMode(input: Parameters<typeof resolve>[0], model?: ModelTarget): boolean {
  const state = resolve(input).full_codemode
  if (state.source === "env") return state.enabled
  const value = latest(input.entries, "full_codemode")
  if (typeof value !== "object" && state.source !== "default") return state.enabled
  if (typeof value === "object" && model) {
    const ids = model.modelID && model.modelID !== model.id ? [model.id, model.modelID] : [model.id]
    const names = [
      ...ids.flatMap((id) => [`${model.providerID}/${id}`, id, id.slice(id.lastIndexOf("/") + 1)]),
      ...(model.family ? [model.family] : []),
    ]
    const matched = Object.entries(value).findLast(([pattern]) =>
      names.some((name) => Wildcard.match(name, pattern, true)),
    )
    if (matched) return matched[1]
  }
  if (onByDefault(input.channel)) return true
  if (!model) return false
  const family = model.family?.trim().toLowerCase()
  const id = `${model.id} ${model.modelID ?? ""}`.toLowerCase().replace(/[^a-z0-9]+/g, "-")
  const entry = fullCodeModeAllowlist.find((item) => (family ? family.split("-")[0] === item.family : item.id.test(id)))
  return entry !== undefined && !entry.legacy.test(family ? `${family}-${id}` : id)
}
