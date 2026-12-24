export * as FlagResolve from "./resolve.js"

import { Context, Record } from "effect"
import type { ConfigExperimental } from "@opencode/schema/config/experimental"
import { ConfigFlag } from "@opencode/schema/config/flag"
import type { Document, Entry } from "@opencode/schema/config"

export interface State {
  readonly enabled: boolean
  /** Where `enabled` came from, highest priority first. */
  readonly source: "env" | "config" | "default"
}

export type FullCodeModeSetting = ConfigExperimental.FullCodeMode | undefined

/**
 * `OPENCODE_FLAGS`, a comma-separated list such as `artifacts,-media_blob`; a leading `-` turns a flag off, and
 * `all` enables all flags except opt-in-only flags and any disabled in the same list, as in `all,-media_blob`.
 */
export const Overrides = Context.Reference<string | undefined>("@opencode/Flag/Overrides", {
  defaultValue: () => process.env.OPENCODE_FLAGS,
})

// Any other channel, such as a release or a branch preview build, keeps flags off so none turns on by accident.
const onByDefault = (channel: string) => channel === "local" || channel === "dev"

const parseEnv = (overrides?: string) =>
  new Map(
    (overrides ?? "")
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean)
      .map((item): [string, boolean] => (item.startsWith("-") ? [item.slice(1), false] : [item, true])),
  )

const latestExperimental = (entries: readonly Entry[]) =>
  entries.findLast((entry): entry is Document => entry.type === "document" && entry.info.experimental !== undefined)
    ?.info.experimental

/**
 * Resolves every flag: `OPENCODE_FLAGS` (`key` or `-key`, then `all`), then `experimental.<key>` from the highest-priority
 * document that sets `experimental` (the same document every other `experimental` setting reads), then `all_flags: true`
 * from the highest-priority document that sets `all_flags`, so a global switch survives a project's own `experimental`
 * block, then on in every build for `defaultOn` flags and on for local and dev builds otherwise. `all_flags: false` falls
 * through rather than turning flags off. Opt-in-only flags skip both wildcards and default to off on every channel.
 * Local-only flags are off outside local and dev builds, whatever the environment or config say.
 * A remote kill switch belongs above `OPENCODE_FLAGS` here.
 */
export function resolve(input: {
  readonly entries: readonly Entry[]
  readonly channel: string
  readonly overrides?: string
}) {
  const env = parseEnv(input.overrides)
  const all = env.get(ConfigFlag.wildcard) === true
  const experimental = latestExperimental(input.entries)
  const allFlags =
    input.entries.findLast(
      (entry): entry is Document => entry.type === "document" && entry.info.experimental?.all_flags !== undefined,
    )?.info.experimental?.all_flags === true
  return Record.map(ConfigFlag.registry, (_, key): State => {
    if (ConfigFlag.localOnly.has(key) && !onByDefault(input.channel)) return { enabled: false, source: "default" }
    const optInOnly = ConfigFlag.optInOnly.has(key)
    const override = env.get(key) ?? (all && !optInOnly ? true : undefined)
    const raw = experimental?.[key]
    // An object map on `full_codemode` keeps the flag's runtime enabled while scoping which models use it.
    const configured =
      raw !== undefined ? (typeof raw === "boolean" ? raw : true) : allFlags && !optInOnly ? true : undefined
    const [enabled, source]: [boolean, State["source"]] =
      override !== undefined
        ? [override, "env"]
        : configured !== undefined
          ? [configured, "config"]
          : [!optInOnly && (ConfigFlag.defaultOn.has(key) || onByDefault(input.channel)), "default"]
    return { enabled, source }
  })
}

/**
 * Resolves the per-model `full_codemode` setting. Explicit `full_codemode` / `-full_codemode` in `OPENCODE_FLAGS`
 * forces every model on or off; `all` and `all_flags` keep the built-in model allowlist (and any override map) active
 * instead of forcing unsupported models on.
 */
export function fullCodeMode(input: {
  readonly entries: readonly Entry[]
  readonly overrides?: string
}): FullCodeModeSetting {
  const env = parseEnv(input.overrides)
  const explicit = env.get("full_codemode")
  if (explicit !== undefined) return explicit
  const configured = latestExperimental(input.entries)?.full_codemode
  if (configured === false && env.get(ConfigFlag.wildcard) === true) return undefined
  return configured
}
