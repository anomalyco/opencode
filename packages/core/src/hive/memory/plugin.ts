export * as HiveMemoryPlugin from "./plugin.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Model } from "@opencode/schema/model"
import type { Session } from "@opencode/schema/session"
import { Clock, Effect, Semaphore, Stream } from "effect"
import { Flag } from "../../flag.js"
import { HiveTouch } from "../touch.js"
import { HiveMemoryDigest } from "./digest.js"
import { HiveMemoryNotes } from "./notes.js"
import { HiveMemoryOpenSpec } from "./openspec.js"
import { HiveMemoryState } from "./state.js"
import { HiveMemoryTouched } from "./touched.js"
import { HiveMemoryVault } from "./vault.js"

/** The whole conversion, generation and openspec runs included. A timeout interrupts and kills them. */
const ARCHIVE_TIMEOUT = "120 seconds"

export interface Options {
  /**
   * Model of the `$` tier of the active stack for the OpenSpec conversion. When given and it yields nothing, the
   * archive is skipped (and announced) rather than run on the default small model. Without it, the default small model runs.
   */
  readonly model?: () => Effect.Effect<Model.Ref | undefined>
  /** Runs the openspec CLI; tests replace it. */
  readonly runner?: HiveMemoryOpenSpec.Runner
  /** Tells the user something once, as a toast. */
  readonly notice?: (variant: "info" | "warning" | "error", message: string) => Effect.Effect<void>
}

export const make = (options: Options = {}) =>
  define({
    id: "opencode.hive-memory",
    effect: Effect.fn("HiveMemoryPlugin")(function* (ctx) {
      if (!(yield* Flag.enabled("hive"))) return
      const root = ctx.location.directory
      const lock = Semaphore.makeUnsafe(1)
      const pending = new Set<string>()
      const digests = new Map<string, HiveMemoryDigest.Stored[]>()
      let ready = false

      yield* ctx.tool.hook("execute.after", (event) => {
        if (event.status !== "completed" || !HiveMemoryTouched.isHiveAgent(event.agent)) return Effect.void
        for (const item of HiveMemoryTouched.pathsOf(event.tool, event.input, root)) pending.add(item)
        return Effect.void
      })

      // ACP harnesses run their own tools, so their touches arrive through HiveTouch instead of tool hooks.
      const lookups = new Set<Promise<void>>()
      yield* Effect.acquireRelease(
        Effect.sync(() =>
          HiveTouch.listen((sessionID, paths) => {
            const lookup: Promise<void> = Effect.runPromise(
              ctx.session.get({ sessionID: sessionID as Session.ID }).pipe(
                Effect.map((session) => {
                  if (HiveMemoryTouched.isHiveAgent(session.agent)) paths.forEach((item) => pending.add(item))
                }),
                Effect.ignore,
              ),
            ).finally(() => lookups.delete(lookup))
            lookups.add(lookup)
          }),
        ),
        (unlisten) => Effect.sync(unlisten),
      )

      const notice = (variant: "info" | "warning" | "error", message: string) =>
        options.notice ? options.notice(variant, message) : Effect.void
      const unrouted = new Set<string>()

      const generator: HiveMemoryOpenSpec.Generator = {
        // Runs inside the archive's fiber: its signal interrupts the generation with the archive.
        generate: (input, signal) =>
          Effect.runPromise(
            Effect.gen(function* () {
              const model = options.model ? yield* options.model() : undefined
              // `archive` checked the route first; it can only vanish in the instant between.
              if (options.model && model === undefined) return yield* Effect.fail(new Error("The $ tier has no route"))
              const result = yield* ctx.experimental.generate.text({
                prompt: HiveMemoryOpenSpec.prompt(input),
                ...(model ? { model } : {}),
              })
              return HiveMemoryOpenSpec.parse(result.text)
            }),
            { signal },
          ),
      }

      const lastText = Effect.fn("HiveMemoryPlugin.lastText")(function* (sessionID: Session.ID) {
        const messages = yield* ctx.session.context({ sessionID })
        const last = messages.findLast((message) => message.type === "assistant")
        if (last?.type !== "assistant") return ""
        return last.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
      })

      const idle = Effect.fn("HiveMemoryPlugin.idle")(function* (sessionID: Session.ID) {
        const session = yield* ctx.session.get({ sessionID })
        if (!HiveMemoryTouched.isHiveAgent(session.agent)) return
        const now = new Date(yield* Clock.currentTimeMillis)
        const first = !ready
        if (first) {
          yield* Effect.promise(() => HiveMemoryVault.ensure(root))
          ready = true
        }

        if (session.parentID) {
          const text = yield* lastText(sessionID)
          yield* Effect.promise(async () => {
            for (const block of HiveMemoryDigest.extract(text))
              for (const folder of await HiveMemoryDigest.folders(root, block))
                digests.set(folder, [
                  ...(digests.get(folder) ?? []),
                  { ts: now.toISOString(), kind: block.kind, raw: block.raw, stale: false },
                ])
          })
        }

        yield* Effect.promise(() => Promise.all(lookups))
        const changed = yield* Effect.promise(async () => {
          const touched = new Set<string>()
          for (const item of pending) {
            const folder = await HiveMemoryTouched.folderOf(root, item)
            if (folder !== undefined) touched.add(folder)
          }
          pending.clear()
          const added = new Map(digests)
          digests.clear()
          const notes = await HiveMemoryNotes.rebuild({ root, now, touched, digests: added })
          const stale = await HiveMemoryNotes.markStale(root, now)
          const state = await HiveMemoryVault.readState(root)
          const swarm = HiveMemoryTouched.swarmOf(session.agent ?? "") ?? state.swarm
          if (swarm !== state.swarm) await HiveMemoryVault.writeState(root, { ...state, swarm })
          return notes.length + stale.length > 0 || swarm !== state.swarm
        })

        // The conversion belongs to the primary session: a subagent going idle is not the end of the work.
        const archived = session.parentID ? false : yield* archive(now)
        if (first || changed || archived) yield* Effect.promise(() => HiveMemoryState.write(root, now))
      })

      const archive = Effect.fn("HiveMemoryPlugin.archive")(function* (now: Date) {
        const spec = yield* Effect.promise(() => HiveMemoryOpenSpec.readSpec(root))
        if (spec === undefined || !HiveMemoryOpenSpec.verified(spec)) return false
        const digest = HiveMemoryOpenSpec.hash(spec)
        const state = yield* Effect.promise(() => HiveMemoryVault.readState(root))
        if (state.archivedHash === digest || state.failedHash === digest) return false
        // The conversion runs on the stack's `$` route and nothing else: no route, nothing archived, and nothing recorded.
        if (options.model && (yield* options.model()) === undefined) {
          if (!unrouted.has(digest)) {
            unrouted.add(digest)
            yield* notice("warning", "OpenSpec archive skipped: the active stack has no $ tier route. Open /hive to choose a stack.")
          }
          return false
        }
        const result = yield* Effect.tryPromise((signal) =>
          HiveMemoryOpenSpec.archive({ root, spec, generator, signal, runner: options.runner }),
        ).pipe(
          Effect.timeout(ARCHIVE_TIMEOUT),
          Effect.catch((error) =>
            Effect.succeed<HiveMemoryOpenSpec.Result>({ status: "failed", message: String(error) }),
          ),
        )
        if (result.status === "failed" || result.archived === undefined) {
          yield* Effect.logWarning("hive memory: OpenSpec archive failed", { message: result.message })
          yield* notice("warning", `OpenSpec archive failed: ${result.message ?? "unknown error"}`)
          yield* Effect.promise(() => HiveMemoryVault.writeState(root, { ...state, failedHash: digest }))
          return false
        }
        if (result.status === "archived-without-specs")
          {
            yield* Effect.logWarning("hive memory: OpenSpec specs were skipped", { message: result.message })
            yield* notice("warning", `OpenSpec archived without applying spec changes: ${result.message ?? "validation failed twice"}`)
          }
        yield* Effect.promise(async () => {
          await HiveMemoryVault.writeState(root, { ...state, archivedHash: digest, failedHash: undefined })
          await HiveMemoryVault.appendHistory(root, {
            date: now,
            note: `${result.archived}/proposal`,
            summary: summaryOf(spec),
          })
        })
        return true
      })

      yield* ctx.event.subscribe({ types: ["session.execution.succeeded"] }).pipe(
        Stream.runForEach((event) =>
          lock
            .withPermit(idle(event.data.sessionID))
            .pipe(
              Effect.catchCause((cause) => Effect.logWarning("hive memory failed", { cause })),
            ),
        ),
        Effect.forkScoped,
      )
    }),
  })

/** Internal plugin; register it in `plugin/internal.ts` next to the other internal plugins. */
export const Plugin = make()

function summaryOf(spec: string) {
  const title = /^#\s+(.+)$/m.exec(spec)?.[1]
  return title ? `Archived ${title}` : "Archived .opencode/SPEC.md"
}
