export * as Experimental from "./experimental.js"

import type { Document, Entry } from "@opencode/schema/config"
import type { ConfigExperimental } from "@opencode/schema/config/experimental"

export function latest<K extends keyof ConfigExperimental.Info>(
  entries: readonly Entry[],
  key: K,
): ConfigExperimental.Info[K] | undefined {
  return entries.findLast(
    (entry): entry is Document => entry.type === "document" && entry.info.experimental?.[key] !== undefined,
  )?.info.experimental?.[key]
}
