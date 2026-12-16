export * as ConfigLspPlugin from "./lsp.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Entry } from "@opencode/schema/config"
import type { Lsp as Schema } from "@opencode/schema/lsp"
import { Effect } from "effect"
import { Config } from "../../config.js"
import { Lsp } from "../../lsp.js"
import { make } from "../../lsp/builtins.js"
import { ConfigEntryObserver } from "./entry-observer.js"

export const Plugin = define({
  id: "opencode.config.lsp",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const lsp = yield* Lsp.Service
    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, lsp.reload())

    yield* lsp.transform((editor) => {
      const builtIns = make()
      builtIns.forEach(editor.set)
      const configured = resolve(loaded.entries)
      if (configured === undefined || configured === true) return
      if (configured === false) {
        builtIns.forEach((server) => editor.remove(server.name))
        return
      }

      for (const [name, entry] of Object.entries(configured)) {
        if (!entry.command || entry.disabled) {
          editor.remove(name)
          continue
        }
        const builtIn = builtIns.find((server) => server.name === name)
        const current: Schema.Server = {
          name,
          command: entry.command,
          extensions: entry.extensions ?? builtIn?.extensions ?? [],
          markers: builtIn?.markers,
          languageIds: builtIn?.languageIds,
          refresh: builtIn?.refresh,
          env: { ...builtIn?.env, ...entry.env },
          initialization: { ...builtIn?.initialization, ...entry.initialization },
        }
        editor.set(current)
      }
    })
  }),
})

type EntryValue = {
  command?: readonly string[]
  extensions?: readonly string[]
  disabled?: boolean
  env?: Record<string, string>
  initialization?: Record<string, unknown>
}

// Same merge rules as formatter: later documents win, a boolean resets, an object merges named servers.
function resolve(entries: readonly Entry[]) {
  return entries.reduce<boolean | Record<string, EntryValue> | undefined>((result, entry) => {
    if (entry.type !== "document" || entry.info.lsp === undefined) return result
    if (typeof entry.info.lsp === "boolean") return entry.info.lsp
    return Object.entries(entry.info.lsp).reduce<Record<string, EntryValue>>(
      (merged, [name, raw]) => {
        const item = raw as EntryValue
        const previous = merged[name]
        merged[name] = {
          ...previous,
          ...item,
          env: { ...previous?.env, ...item.env },
          initialization: { ...previous?.initialization, ...item.initialization },
        }
        return merged
      },
      typeof result === "object" ? { ...result } : {},
    )
  }, undefined)
}
