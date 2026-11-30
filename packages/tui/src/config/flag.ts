import { FlagResolve } from "@opencode/core/flag/resolve"
import type { ConfigFlag } from "@opencode/schema/config/flag"

/**
 * Whether feature flag `key` is on in this TUI. It applies core's rules to `OPENCODE_FLAGS` and the TUI config's own
 * `experimental` settings rather than the server's config, so the TUI and the server can differ.
 */
export function flagEnabled(key: ConfigFlag.Key, experimental: Record<string, boolean> | undefined, channel: string) {
  return FlagResolve.resolve({
    entries: [{ type: "document", info: { experimental } }],
    channel,
    overrides: process.env.OPENCODE_FLAGS,
  })[key].enabled
}
