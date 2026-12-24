export * as ConfigObservers from "./observers.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Context, Plugin } from "@opencode/plugin/effect/plugin"
import type { Entry } from "@opencode/schema/config"
import { Global } from "@opencode/util/global"
import { Effect, type Scope } from "effect"
import path from "path"
import { Config } from "../../config.js"
import { LocationWatcherPolicy } from "../../filesystem/location-watcher-policy.js"
import { Image } from "../../image.js"
import { Location } from "../../location.js"
import { AbsolutePath } from "../../schema.js"
import { SessionCompaction } from "../../session/compaction.js"
import { SessionSkillAdherence } from "../../session/skill-adherence.js"
import { ShellSelect } from "../../shell/select.js"
import { Snapshot } from "../../snapshot.js"
import { ToolOutput } from "../../tool-output.js"
import { WorktreeStrategies } from "../../worktree/strategies.js"
import { ConfigIntegration } from "../integration.js"
import { ConfigEntryObserver } from "./entry-observer.js"

type Loaded = { readonly entries: readonly Entry[] }

/**
 * Builds the built-in single-key config observer for one domain: read the domain's entries once,
 * then reapply the selected key to its editor whenever the config changes.
 */
function observer<Domain extends { readonly reload: () => Effect.Effect<void> }, R, R2>(input: {
  readonly id: string
  readonly service: (ctx: Context) => Effect.Effect<Domain, never, R>
  readonly apply: (domain: Domain, loaded: Loaded) => Effect.Effect<unknown, never, R2>
}): Plugin<Config.Service | R | R2 | Scope.Scope> {
  return define({
    id: input.id,
    effect: Effect.fn(function* (ctx) {
      const config = yield* Config.Service
      const domain = yield* input.service(ctx)
      const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, domain.reload())
      yield* input.apply(domain, loaded)
    }),
  })
}

// Integration defaults apply only when no higher layer sets the key. Ordinary files still merge field by field.
function layers(entries: readonly Entry[], key: "media" | "compaction") {
  const last = entries.findLastIndex((entry) => entry.type === "document" && entry.info[key] !== undefined)
  return entries.filter((entry, index) => !(entry instanceof ConfigIntegration.Document) || index === last)
}

export const image = observer({
  id: "opencode.config.image",
  service: () => Image.Service,
  apply: (image, loaded) =>
    image.transform((editor) => {
      for (const entry of layers(loaded.entries, "media")) {
        if (entry.type !== "document") continue
        const configured = entry.info.media?.image
        if (!configured) continue
        editor.configure({
          ...(configured.auto_resize === undefined ? {} : { autoResize: configured.auto_resize }),
          ...(configured.max_width === undefined ? {} : { maxWidth: configured.max_width }),
          ...(configured.max_height === undefined ? {} : { maxHeight: configured.max_height }),
          ...(configured.max_base64_bytes === undefined ? {} : { maxBase64Bytes: configured.max_base64_bytes }),
        })
      }
    }),
})

export const compaction = observer({
  id: "opencode.config.compaction",
  service: () => SessionCompaction.Service,
  apply: (compaction, loaded) =>
    compaction.transform((editor) => {
      for (const entry of layers(loaded.entries, "compaction")) {
        if (entry.type !== "document" || !entry.info.compaction) continue
        const decoded =
          entry.info.compaction.skills === undefined
            ? undefined
            : SessionSkillAdherence.decode(entry.info.compaction.skills)
        editor.configure({
          ...(entry.info.compaction.auto === undefined ? {} : { auto: entry.info.compaction.auto }),
          ...(entry.info.compaction.background === undefined ? {} : { background: entry.info.compaction.background }),
          ...(entry.info.compaction.buffer === undefined ? {} : { buffer: entry.info.compaction.buffer }),
          // WHY (pQp): pass the configured context-size classes to the compaction service; an
          // explicit list replaces the built-in defaults.
          ...(entry.info.compaction.thresholds === undefined
            ? {}
            : { thresholds: entry.info.compaction.thresholds }),
          ...(entry.info.compaction.keep?.tokens === undefined ? {} : { keep: entry.info.compaction.keep.tokens }),
          // WHY (pQp/Skill-Adherence-Plan.md §04): global skill-adherence policy beside the trigger.
          ...(decoded?.ok ? { skillAdherence: decoded.value } : {}),
        })
      }
    }),
})

export const toolOutput = observer({
  id: "opencode.config.tool-output",
  service: () => ToolOutput.Service,
  apply: (output, loaded) =>
    output.transform((editor) => {
      const configured = Config.latest(loaded.entries, "tool_output")
      if (!configured) return
      editor.configure({
        ...(configured.max_lines === undefined ? {} : { maxLines: configured.max_lines }),
        ...(configured.max_bytes === undefined ? {} : { maxBytes: configured.max_bytes }),
      })
    }),
})

export const snapshot = observer({
  id: "opencode.config.snapshot",
  service: () => Snapshot.Service,
  apply: (snapshot, loaded) =>
    snapshot.transform((editor) => {
      const configured = Config.latest(loaded.entries, "snapshots")
      if (configured === undefined) return
      editor.configure(configured)
    }),
})

export const shell = observer({
  id: "opencode.config.shell",
  service: () => ShellSelect.Service,
  apply: (shell, loaded) =>
    shell.transform((editor) => {
      const configured = Config.latest(loaded.entries, "shell")
      if (configured) editor.configure(configured)
    }),
})

export const websearch = observer({
  id: "opencode.config.websearch",
  service: (ctx) => Effect.succeed(ctx.websearch),
  apply: (websearch, loaded) =>
    websearch.transform((editor) => {
      const selection = Config.latest(loaded.entries, "websearch")
      if (selection === false) editor.default.set(false)
      if (selection) editor.default.set(selection.provider)
    }),
})

export const locationWatcher = observer({
  id: "opencode.config.location-watcher",
  service: () => LocationWatcherPolicy.Service,
  apply: (policy, loaded) =>
    policy.transform((editor) => {
      for (const entry of loaded.entries) {
        if (entry.type !== "document" || !entry.info.watcher?.ignore) continue
        editor.add(entry.info.watcher.ignore)
      }
    }),
})

export const worktree = observer({
  id: "opencode.config.worktree",
  service: () => WorktreeStrategies.Service,
  apply: (worktrees, loaded) =>
    Effect.gen(function* () {
      const location = yield* Location.Service
      const global = yield* Global.Service
      yield* worktrees.transform((editor) => {
        for (const entry of loaded.entries) {
          if (entry.type !== "document" || !entry.info.worktree) continue
          const directory = entry.info.worktree.directory
          editor.configure({
            directory: AbsolutePath.make(
              directory.startsWith("~/")
                ? path.join(global.home, directory.slice(2))
                : path.resolve(location.project.canonical, directory),
            ),
          })
        }
      })
    }),
})
