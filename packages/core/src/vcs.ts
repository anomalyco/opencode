export * as Vcs from "./vcs.js"

import path from "path"
import { Cause, Context, Deferred, Effect, Fiber, FiberSet, Layer, Schema, Semaphore, Stream } from "effect"
import type { VcsDefinition, VcsEditor } from "@opencode/plugin/effect/vcs"
import { FileDiff } from "@opencode/schema/file-diff"
import { FileSystem } from "@opencode/schema/filesystem"
import { Base, BranchList, FileStatus, Info, Mode, Untracked } from "@opencode/schema/vcs"
import { VcsEvent } from "@opencode/schema/vcs-event"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Environment } from "./environment/index.js"
import { Location } from "./location.js"
import { Project } from "./project.js"
import { Bus } from "./bus.js"
import { State } from "./state.js"
import { emptyPatch, MAX_TOTAL_PATCH_BYTES, PATCH_CONTEXT_LINES } from "./vcs/patch.js"

export { Base, BranchList, FileStatus, Info, Mode, Untracked }

const trustedProviders = new WeakSet<VcsDefinition>()

/** Mark a built-in provider whose output already satisfies the VCS schemas and total patch byte cap. */
export const trust = <T extends VcsDefinition>(provider: T): T => {
  trustedProviders.add(provider)
  return provider
}

interface InflightEntry {
  readonly provider: VcsDefinition
  readonly deferred: Deferred.Deferred<unknown, unknown>
  waiters: number
  done: boolean
  fiber?: Fiber.Fiber<void>
}

export class DiffError extends Schema.TaggedError<DiffError>()("Vcs.DiffError", {
  message: Schema.String,
}) {}

export class InitializeError extends Schema.TaggedError<InitializeError>()("Vcs.InitializeError", {
  kind: Schema.Literals(["missing", "conflict", "unknown", "unsupported", "failed"]),
}) {}

export interface DiffOptions {
  readonly context?: number
  readonly base?: string
  readonly untracked?: Untracked
}

export interface BranchOptions {
  readonly search?: string
  readonly limit?: number
}

export interface Adapter {
  readonly info: () => Effect.Effect<Info>
  readonly base?: () => Effect.Effect<Base | null, DiffError>
  readonly branches: (options?: BranchOptions) => Effect.Effect<BranchList>
  readonly status: () => Effect.Effect<FileStatus[]>
  readonly diff: (mode: Mode, options?: DiffOptions) => Effect.Effect<FileDiff.Info[], DiffError>
}

export interface Interface extends Adapter, State.Transformable<VcsEditor> {
  readonly base: () => Effect.Effect<Base | null, DiffError>
  readonly initialize: (providerID: string) => Effect.Effect<void, InitializeError>
}

interface Data {
  readonly providers: Map<string, VcsDefinition>
  selection?: string
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Vcs") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    const fs = yield* FSUtil.Service
    const location = yield* Location.Service
    const bus = yield* Bus.Service
    const root = yield* Effect.scope
    const fork = yield* FiberSet.makeRuntime<never, void, never>()
    const vcs = location.vcs
    const current: { info: Info } = { info: { branch: {} } }
    const refreshLock = Semaphore.makeUnsafe(1)
    const scope = {
      directory: location.directory,
      worktree: location.project.directory,
      canonical: location.project.canonical,
      ...(vcs ? { store: vcs.store } : {}),
    }
    const decodeInfo = Schema.decodeUnknownEffect(Schema.toType(Info))
    const decodeBase = Schema.decodeUnknownEffect(Schema.NullOr(Base))
    const decodeBranches = Schema.decodeUnknownEffect(BranchList)
    const decodeStatus = Schema.decodeUnknownEffect(Schema.Array(FileStatus))
    const decodeDiff = Schema.decodeUnknownEffect(Schema.Array(FileDiff.Info))

    const inflight = new Map<string, InflightEntry>()

    const invalidate = () => {
      if (inflight.size > 0) inflight.clear()
    }

    const releaseInflight = (key: string, entry: InflightEntry) => {
      entry.waiters--
      if (entry.waiters > 0 || entry.done) return Effect.void
      if (inflight.get(key) === entry) inflight.delete(key)
      return entry.fiber ? Fiber.interrupt(entry.fiber) : Effect.void
    }

    const coalesce = <A, E>(input: {
      readonly key: string
      readonly provider: VcsDefinition
      readonly run: Effect.Effect<A, E>
    }): Effect.Effect<A, E> =>
      Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          const existing = inflight.get(input.key)
          if (existing && existing.provider === input.provider) {
            existing.waiters++
            return yield* restore(Deferred.await(existing.deferred as Deferred.Deferred<A, E>)).pipe(
              Effect.onExit(() => releaseInflight(input.key, existing)),
            )
          }
          const deferred = Deferred.makeUnsafe<A, E>()
          const entry: InflightEntry = {
            provider: input.provider,
            deferred: deferred as Deferred.Deferred<unknown, unknown>,
            waiters: 1,
            done: false,
          }
          inflight.set(input.key, entry)
          const fiber = yield* input.run.pipe(
            Effect.onExit((exit) =>
              Effect.sync(() => {
                entry.done = true
                if (inflight.get(input.key) === entry) inflight.delete(input.key)
                Deferred.doneUnsafe(deferred, exit)
              }),
            ),
            Effect.ignoreCause,
            Effect.forkIn(root, { startImmediately: true }),
          )
          entry.fiber = fiber
          return yield* restore(Deferred.await(deferred)).pipe(Effect.onExit(() => releaseInflight(input.key, entry)))
        }),
      )

    const state: State.Interface<Data, VcsEditor> = State.create<Data, VcsEditor>({
      name: "vcs",
      initial: () => ({ providers: new Map() }),
      editor: (editor) => ({
        add: (provider) => {
          invalidate()
          editor.providers.set(provider.id, provider)
        },
        default: {
          get: () => editor.selection,
          set: (selection) => {
            invalidate()
            editor.selection = selection
          },
        },
      }),
      notify: () => {
        invalidate()
        return State.reconcile(root, fork, () => refresh())
      },
    })
    const selected = () => {
      const value = state.get()
      const id = value.selection ?? vcs?.type
      return id ? value.providers.get(id) : undefined
    }
    const protect = <A>(provider: VcsDefinition, operation: string, effect: Effect.Effect<A, unknown>, fallback: A) =>
      effect.pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterrupts(cause)
            ? Effect.failCause(cause).pipe(Effect.orDie)
            : Effect.logWarning("vcs provider failed", { provider: provider.id, operation, cause }).pipe(
                Effect.as(fallback),
              ),
        ),
      )
    const review = <A>(provider: VcsDefinition, operation: "base" | "diff", effect: Effect.Effect<A, unknown>) =>
      effect.pipe(
        Effect.catchCause((cause) => {
          if (Cause.hasInterrupts(cause)) return Effect.failCause(cause).pipe(Effect.orDie)
          const error = Cause.squash(cause)
          return Effect.logWarning("vcs provider failed", { provider: provider.id, operation, cause }).pipe(
            Effect.andThen(
              Effect.fail(
                error instanceof DiffError
                  ? error
                  : new DiffError({
                      message:
                        operation === "base"
                          ? "VCS provider could not resolve a review base"
                          : "VCS provider could not produce a diff",
                    }),
              ),
            ),
          )
        }),
      )
    const refresh = Effect.fn("Vcs.refresh")(function* () {
      const changed = yield* Effect.gen(function* () {
        const provider = selected()
        const next: Info = provider
          ? {
              ...(yield* protect(provider, "info", provider.info(scope).pipe(Effect.flatMap(decodeInfo)), {
                branch: {},
              })),
              provider: provider.id,
            }
          : { branch: {} }
        const changed = current.info.branch.current !== next.branch.current
        current.info = next
        return changed
      }).pipe(Semaphore.withPermit(refreshLock))
      if (!changed) return
      invalidate()
      // Legacy listeners can publish nested updates before streams and SSE receive
      // this event. Re-announce the latest branch if publication was overtaken.
      while (true) {
        const branch = current.info.branch.current
        yield* bus.publish(VcsEvent.BranchUpdated, { branch })
        if (branch === current.info.branch.current) return
      }
    })

    if (vcs && environment.local) {
      const store = yield* fs.realPath(vcs.store).pipe(Effect.orElseSucceed(() => vcs.store))
      const isBranchMetadata =
        vcs.type === "git"
          ? (file: string) => path.basename(file) === "HEAD" && FSUtil.contains(store, file)
          : (file: string) => path.resolve(file) === path.join(store, "branch")
      yield* bus.subscribe(FileSystem.Event.Changed).pipe(
        Stream.runForEach((event) => {
          invalidate()
          if (!isBranchMetadata(event.data.file)) return Effect.void
          return refresh().pipe(
            Effect.catchCauseIf(
              (cause) => !Cause.hasInterrupts(cause),
              (cause) => Effect.logWarning("vcs refresh failed", { file: event.data.file, cause }),
            ),
            Effect.withSpan("Vcs.refreshBranch", { attributes: { file: event.data.file } }),
          )
        }),
        Effect.forkScoped({ startImmediately: true }),
      )
    }

    return Service.of({
      transform: state.transform,
      reload: state.reload,
      initialize: Effect.fn("Vcs.initialize")(function* (providerID: string) {
        if (!environment.available) return yield* new InitializeError({ kind: "unsupported" })
        const type = yield* Environment.typeFollowing(environment.files, location.project.directory).pipe(
          Effect.catchTags({
            "Environment.NotFound": () => Effect.undefined,
            "Environment.Failed": () => Effect.fail(new InitializeError({ kind: "failed" })),
          }),
        )
        if (type !== "directory") return yield* new InitializeError({ kind: "missing" })
        if (
          yield* Project.root(
            { exists: (target) => Environment.exists(environment.files, target) },
            location.project.directory,
            undefined,
            environment.path,
          )
        )
          return yield* new InitializeError({ kind: "conflict" })
        const provider = state.get().providers.get(providerID)
        if (!provider) return yield* new InitializeError({ kind: "unknown" })
        if (!provider.init) return yield* new InitializeError({ kind: "unsupported" })
        yield* provider
          .init(scope)
          .pipe(
            Effect.catchCause((cause) =>
              Cause.hasInterrupts(cause)
                ? Effect.failCause(cause).pipe(Effect.orDie)
                : Effect.logWarning("vcs initialization failed", { provider: providerID, cause }).pipe(
                    Effect.andThen(Effect.fail(new InitializeError({ kind: "failed" }))),
                  ),
            ),
          )
        invalidate()
      }),
      info: Effect.fn("Vcs.info")(function* () {
        return current.info
      }),
      base: Effect.fn("Vcs.base")(function* () {
        const provider = selected()
        if (!provider?.base) return null
        const raw = trustedProviders.has(provider)
          ? provider.base(scope)
          : provider.base(scope).pipe(Effect.flatMap(decodeBase))
        return yield* coalesce({
          key: "base",
          provider,
          run: review(provider, "base", raw),
        })
      }),
      branches: Effect.fn("Vcs.branches")(function* (options?: BranchOptions) {
        const provider = selected()
        if (!provider) return []
        const raw = provider.branches({ ...scope, ...options })
        const decoded = trustedProviders.has(provider) ? raw : raw.pipe(Effect.flatMap(decodeBranches))
        const rows = yield* coalesce({
          key: `branches\0${options?.search ?? ""}\0${options?.limit ?? ""}`,
          provider,
          run: protect(provider, "branches", decoded, [] as BranchList),
        })
        return rows.slice()
      }),
      status: Effect.fn("Vcs.status")(function* () {
        const provider = selected()
        if (!provider) return []
        const raw = provider.status(scope)
        const decoded = trustedProviders.has(provider)
          ? raw.pipe(Effect.map((rows) => Array.from(rows)))
          : raw.pipe(
              Effect.flatMap(decodeStatus),
              Effect.map((rows) => Array.from(rows)),
            )
        const rows = yield* coalesce({
          key: "status",
          provider,
          run: protect(provider, "status", decoded, [] as FileStatus[]),
        })
        return rows.slice()
      }),
      diff: Effect.fn("Vcs.diff")(function* (mode: Mode, options?: DiffOptions) {
        const provider = selected()
        if (!provider) return []
        const context = options?.context ?? PATCH_CONTEXT_LINES
        const trusted = trustedProviders.has(provider)
        const raw = provider.diff({
          ...scope,
          mode,
          ...(options?.base !== undefined ? { base: options.base } : {}),
          ...(options?.untracked !== undefined ? { untracked: options.untracked } : {}),
          context,
          maxOutputBytes: MAX_TOTAL_PATCH_BYTES,
        })
        const rows = yield* coalesce({
          key: `diff\0${mode}\0${options?.base ?? ""}\0${options?.untracked ?? ""}\0${context}`,
          provider,
          run: review(
            provider,
            "diff",
            trusted
              ? raw.pipe(Effect.map((items) => Array.from(items)))
              : raw.pipe(
                  Effect.flatMap(decodeDiff),
                  Effect.map((items) => {
                    let total = 0
                    return items.map((row) => {
                      const bytes = Buffer.byteLength(row.patch)
                      if (total + bytes > MAX_TOTAL_PATCH_BYTES) return { ...row, patch: emptyPatch(row.file) }
                      total += bytes
                      return row
                    })
                  }),
                ),
          ),
        })
        return rows.slice()
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer: layer,
  deps: [Environment.node, FSUtil.node, Location.node, Bus.node],
})
