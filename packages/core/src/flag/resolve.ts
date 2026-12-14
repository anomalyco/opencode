export * as FlagResolve from "./resolve.js"

import { Context, Record } from "effect"
import { ConfigFlag } from "@opencode/schema/config/flag"
import type { Entry } from "@opencode/schema/config"
import { Experimental } from "../config/experimental.js"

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

/**
 * Resolves every flag: `OPENCODE_FLAGS` (`key` or `-key`, then `all`), then `experimental.<key>` from the highest-priority
 * document that sets that key, then `all_flags: true`, then on for local and dev builds.
 * `all_flags: false` falls through rather than turning flags off.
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
  const allFlags = Experimental.latest(input.entries, "all_flags")
  return Record.map(ConfigFlag.registry, (_, key): State => {
    if (ConfigFlag.localOnly.has(key) && !onByDefault(input.channel)) return { enabled: false, source: "default" }
    const optInOnly = ConfigFlag.optInOnly.has(key)
    const override = env.get(key) ?? (all && !optInOnly ? true : undefined)
    const configured = Experimental.latest(input.entries, key) ?? (allFlags && !optInOnly ? true : undefined)
    const [enabled, source]: [boolean, State["source"]] =
      override !== undefined
        ? [override, "env"]
        : configured !== undefined
          ? [configured, "config"]
          : [!optInOnly && onByDefault(input.channel), "default"]
    return { enabled, source }
  })
}
