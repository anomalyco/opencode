// Mini loads the config module, and must not bundle Core, so the flag hooks live here rather than in "./index".
import { FlagResolve } from "@opencode/core/flag/resolve"
import type { ConfigFlag } from "@opencode/schema/config/flag"
import { useTuiApp } from "../context/runtime"
import { useConfig } from "."

/**
 * Whether feature flag `key` is on in this TUI. It applies core's rules to `OPENCODE_FLAGS` and the TUI config's own
 * `experimental` settings rather than the server's config, so the TUI and the server can differ.
 */
export function flagEnabled(key: ConfigFlag.Key, experimental: Record<string, boolean> | undefined, channel: string) {
  return flagState(key, experimental, channel).enabled
}

/** As {@link flagEnabled}, with what decided it: `env` when `OPENCODE_FLAGS` did, which no setting overrides. */
export function flagState(key: ConfigFlag.Key, experimental: Record<string, boolean> | undefined, channel: string) {
  return FlagResolve.resolve({
    entries: [{ type: "document", info: { experimental } }],
    channel,
    overrides: process.env.OPENCODE_FLAGS,
  })[key]
}

/** Reactive accessor for the `rich_media` feature flag. */
export function useRichMedia() {
  const config = useConfig()
  const app = useTuiApp()
  return () => flagEnabled("rich_media", config.data.experimental, app.channel)
}

/** Reactive accessor for the `home_activity` feature flag. */
export function useHomeActivity() {
  const config = useConfig()
  const app = useTuiApp()
  return () => flagEnabled("home_activity", config.data.experimental, app.channel)
}

/**
 * Whether the transcript shows the files tools return: with rich media unless `session.image_preview` is false, and
 * otherwise only when it is true.
 */
export function useTranscriptMedia() {
  const config = useConfig()
  const richMedia = useRichMedia()
  return () =>
    richMedia() ? config.data.session?.image_preview !== false : config.data.session?.image_preview === true
}
