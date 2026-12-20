export * as Plugin from "./plugin.js"
export { Event, GuiBundle, GuiFile, ID, Info, Source, State } from "@opencode/schema/plugin"

import { readdir, readFile, realpath, stat } from "node:fs/promises"
import path from "node:path"
import { Plugin } from "@opencode/schema/plugin"
import { FSUtil } from "@opencode/util/fs-util"
import { Hash } from "@opencode/util/hash"
import { Node } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import type { PersistentPty } from "./persistent-pty.js"
import { Cause, Context, Effect, Exit, Latch, Layer, Logger, Queue, References, Scope, Semaphore, Tracer } from "effect"
import { Bus } from "./bus.js"
import { PluginHost } from "./plugin/host.js"
import { type Failure, type Generation, Service } from "./plugin/service.js"
import { State } from "./state.js"

export { awaitActivation, type Failure, type Generation, type Interface, Service } from "./plugin/service.js"

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const scope = yield* Scope.make()
    // One slot per requested definition in activation order, including ones whose setup failed, so
    // the prefix diff below stays index-aligned and a failed revision is not retried until it changes.
    const active = new Map<Plugin.ID, Slot>()
    const lock = Semaphore.makeUnsafe(1)
    const ready = yield* Latch.make(true)
    const pending = new Set<object>()
    let closed = false
    const holdUnsafe = () => {
      if (closed) return Effect.void
      const token = {}
      pending.add(token)
      ready.closeUnsafe()
      return Effect.sync(() => {
        if (pending.delete(token) && pending.size === 0) ready.openUnsafe()
      })
    }
    const hold = () => Effect.sync(holdUnsafe)
    const pendingFailures = yield* Queue.unbounded<PendingFailure>()
    let discovered: readonly Failure[] = []
    let inventory: Plugin.Info[] = []
    const snapshot = () => [...Array.from(active.values()).map(slotInfo), ...discovered]
    // A changed `./gui-experimental` bundle alone restarts nothing; its revision is part of what changes, so the event
    // tells the app to reload it.
    const publish = State.changes(
      (items: readonly Plugin.Info[]) => [items, Array.from(active.values(), (entry) => entry.plugin.gui?.revision)],
      () => bus.publish(Plugin.Event.Updated, {}).pipe(Effect.asVoid),
    )
    const list = Effect.fn("Plugin.list")(function* () {
      return inventory
    })
    const gui = Effect.fn("Plugin.gui")(function* (
      id: Plugin.ID,
      options?: { readonly includeFiles?: boolean; readonly revision?: string },
    ) {
      const gui = active.get(id)?.plugin.gui
      if (!gui) return undefined
      const base = {
        directory: gui.directory,
        manifest: gui.manifest,
        revision: gui.revision,
        options: gui.options,
      }
      if (!options?.includeFiles) return base satisfies Plugin.GuiBundle
      const read = yield* Effect.promise(() => readGuiFiles(gui.directory))
      if ("error" in read) return { ...base, filesError: read.error } satisfies Plugin.GuiBundle
      const revision = Hash.sha256(JSON.stringify([gui.revision, read.files]))
      if (options.revision && options.revision === revision) return { ...base, revision } satisfies Plugin.GuiBundle
      return { ...base, revision, files: read.files } satisfies Plugin.GuiBundle
    })
    const makeHost = yield* PluginHost.makeFactory({ list })
    const load = Effect.fnUntraced(function* (plugin: Generation) {
      const activation: Activation = { plugin, scope: yield* Scope.fork(scope) }
      const inherit = yield* State.inherit()
      const grouped = State.group((failure, refresh) => {
        activation.failure = {
          error: `Plugin disabled after ${failure.state}.transform failed. Check server logs for details.`,
          ref: `err_${crypto.randomUUID().slice(0, 8)}`,
        }
        Queue.offerUnsafe(pendingFailures, {
          plugin,
          scope: activation.scope,
          failure,
          refresh,
          ref: activation.failure.ref,
          release: holdUnsafe(),
        })
      })
      const host = makeHost(plugin.id)
      const exit = yield* Effect.suspend(() => plugin.effect(host)).pipe(
        grouped,
        inherit,
        Effect.updateContext((context: Context.Context<never>) =>
          Context.make(Scope.Scope, activation.scope).pipe(
            Context.add(Logger.CurrentLoggers, Context.get(context, Logger.CurrentLoggers)),
            Context.add(References.MinimumLogLevel, Context.get(context, References.MinimumLogLevel)),
            Context.add(Tracer.Tracer, Context.get(context, Tracer.Tracer)),
          ),
        ),
        Effect.withSpan("Plugin.load", { attributes: { "plugin.id": plugin.id } }),
        Effect.onExit((exit) =>
          Exit.isFailure(exit) && !activation.failure ? Scope.close(activation.scope, exit) : Effect.void,
        ),
        Effect.exit,
      )
      if (activation.failure || Exit.isSuccess(exit)) return { activation } as const
      yield* Effect.logWarning("failed to load plugin", {
        "plugin.id": plugin.id,
        cause: exit.cause,
      })
      return { error: Cause.pretty(exit.cause) } as const
    })

    const activate = Effect.fn("Plugin.activate")(function* (
      plugins: readonly Generation[],
      failures: readonly Failure[] = [],
    ) {
      const definitions = plugins.map((plugin) => ({ ...plugin, id: Plugin.ID.make(plugin.id) }))
      const ids = new Set<Plugin.ID>()
      for (const definition of definitions) {
        if (ids.has(definition.id)) yield* Effect.die(new Error(`Duplicate plugin ID: ${definition.id}`))
        ids.add(definition.id)
      }

      yield* Effect.acquireUseRelease(
        hold(),
        () =>
          lock.withPermit(
            Effect.gen(function* () {
              if (closed) return
              discovered = failures
              const current = Array.from(active.values())
              const changed = definitions.findIndex((definition, index) => {
                const entry = current[index]
                return entry?.plugin.id !== definition.id || entry.plugin.revision !== definition.revision
              })
              const prefix = changed === -1 ? definitions.length : changed
              for (const definition of definitions.slice(0, prefix)) {
                const entry = active.get(definition.id)
                if (entry) active.set(definition.id, { ...entry, plugin: definition })
              }
              if (prefix === definitions.length && active.size === definitions.length) {
                inventory = snapshot()
                yield* publish(inventory)
                return
              }

              yield* State.batch(
                Effect.gen(function* () {
                  // Registrations are ordered by setup, so only the unchanged prefix can stay alive.
                  const previous = new Map(Array.from(active.entries()).slice(prefix))
                  yield* Effect.forEach(
                    Array.from(previous.entries()).toReversed(),
                    ([id, slot]) =>
                      Effect.gen(function* () {
                        active.delete(id)
                        if (!slot.activation || slot.activation.failure) return
                        // Later plugins, including the config agents and commands, are already closed. A failing
                        // finalizer must not abort the swap, or they stay unregistered until the next reload.
                        yield* Scope.close(slot.activation.scope, Exit.void).pipe(
                          Effect.catchCause((cause) =>
                            Effect.logError("failed to clean up plugin", { "plugin.id": id, cause }),
                          ),
                        )
                      }),
                    { discard: true },
                  )
                  for (const definition of definitions.slice(prefix)) {
                    const slot = previous.get(definition.id)
                    // Reordering healthy registrations does not authorize retrying a failed revision.
                    if (slot?.activation?.failure && slot.plugin.revision === definition.revision) {
                      active.set(definition.id, { ...slot, plugin: definition })
                      continue
                    }
                    const result = yield* load(definition)
                    if (result.activation !== undefined) {
                      active.set(definition.id, {
                        plugin: definition,
                        activation: result.activation,
                      })
                      continue
                    }
                    active.set(definition.id, { plugin: definition, error: result.error })

                    const fallback = slot?.activation
                    if (!fallback || fallback.failure) continue
                    const restored = yield* load(fallback.plugin)
                    if (restored.activation !== undefined) {
                      active.set(definition.id, {
                        plugin: definition,
                        activation: restored.activation,
                        error: result.error,
                      })
                      continue
                    }
                    yield* Effect.logError("failed to restore plugin; deactivating", {
                      "plugin.id": definition.id,
                    })
                  }

                  inventory = snapshot()
                }),
              )
              yield* publish(inventory)
            }),
          ),
        (release) => release,
      )
    })

    yield* Queue.take(pendingFailures).pipe(
      Effect.flatMap((item) =>
        Effect.gen(function* () {
          yield* Effect.logWarning("disabled plugin after transform failure", {
            "plugin.id": item.plugin.id,
            state: item.failure.state,
            ref: item.ref,
            cause: Cause.die(item.failure.cause),
          })
          yield* lock.withPermit(
            Effect.gen(function* () {
              if (closed) return
              // Failure is already recorded on its exact activation, so an old queued item
              // cannot disable a replacement and teardown need not wait for this worker.
              inventory = snapshot()
              const refreshed = yield* State.batch(item.refresh).pipe(Effect.exit)
              yield* publish(inventory)
              if (Exit.isFailure(refreshed))
                yield* Effect.logWarning("failed to refresh state after disabling plugin", {
                  "plugin.id": item.plugin.id,
                  ref: item.ref,
                  cause: refreshed.cause,
                })
            }),
          )
        }).pipe(
          // Cleanup must also be scheduled if an inventory observer fails. User finalizers
          // may await readiness, so never join them under the activation lock or readiness hold.
          Effect.ensuring(
            Scope.close(item.scope, Exit.void).pipe(
              Effect.catchCause((cause) =>
                Effect.logWarning("failed to clean up disabled plugin", {
                  "plugin.id": item.plugin.id,
                  ref: item.ref,
                  cause,
                }),
              ),
              Effect.forkScoped({ startImmediately: true }),
            ),
          ),
          Effect.catchCauseIf(
            (cause) => !Cause.hasInterrupts(cause),
            (cause) =>
              Effect.logError("failed to report disabled plugin", {
                "plugin.id": item.plugin.id,
                ref: item.ref,
                cause,
              }),
          ),
          Effect.ensuring(item.release),
        ),
      ),
      Effect.forever,
      Effect.forkScoped,
    )

    const close = (exit: Exit.Exit<unknown, unknown>) =>
      lock.withPermit(
        Effect.gen(function* () {
          closed = true
          pending.clear()
          ready.openUnsafe()
          active.clear()
          yield* State.shutdown(Scope.close(scope, exit))
        }),
      )
    yield* Effect.addFinalizer(close)

    return Service.of({
      activate,
      close,
      awaitActivation: ready.await,
      hold,
      list,
      gui,
    })
  }),
)

// `plugin` is the requested definition; `activation` is its last activation, which may have
// failed or be an older fallback while the requested revision keeps failing setup.
type Slot = {
  readonly plugin: Generation & { readonly id: Plugin.ID }
  readonly activation?: Activation
  readonly error?: string
}

// Share the activation across slot snapshots so teardown sees failures synchronously,
// including failures discovered after activate() has captured its previous slots.
type Activation = {
  readonly plugin: Generation
  readonly scope: Scope.Closeable
  failure?: { readonly error: string; readonly ref: string }
}

type PendingFailure = {
  readonly plugin: Generation
  readonly scope: Scope.Closeable
  readonly failure: State.Failure
  readonly refresh: Effect.Effect<void>
  readonly ref: string
  readonly release: Effect.Effect<void>
}

const MAX_GUI_WALK_DEPTH = 16
const MAX_GUI_FILES = 512
const MAX_GUI_FILE_BYTES = 2 * 1024 * 1024
const MAX_GUI_TOTAL_BYTES = 16 * 1024 * 1024
const utf8Decoder = new TextDecoder("utf-8", { fatal: true })

// Mirrors `opencode_plugin_runtime::sources::kept` so web/remote clients receive the exact file set
// native desktop reads from disk.
function isKeptGuiFile(rel: string): boolean {
  const parts = rel.split("/")
  const name = parts.pop()
  if (!name) return false
  if (parts.some((dir) => dir.startsWith(".") || dir === "node_modules" || dir === "target")) return false
  if (parts[0] === "icons" && parts.length <= 3 && name.endsWith(".svg")) return true
  if (name === "plugin.toml") return true
  if (name.endsWith(".d.ts")) return false
  return (
    name.endsWith(".js") ||
    name.endsWith(".jsx") ||
    name.endsWith(".ts") ||
    name.endsWith(".tsx") ||
    name.endsWith(".json") ||
    name.endsWith(".html") ||
    name.endsWith(".css") ||
    name.endsWith(".wgsl")
  )
}

function decodeUtf8(bytes: Uint8Array): string | undefined {
  try {
    return utf8Decoder.decode(bytes)
  } catch {
    return undefined
  }
}

async function readGuiFiles(
  directory: string,
): Promise<{ readonly files: Plugin.GuiFile[] } | { readonly error: string }> {
  const root = await realpath(directory).catch(() => undefined)
  if (!root) return { files: [] }
  const visited = new Set<string>([root])
  const out: Plugin.GuiFile[] = []
  const state = { totalBytes: 0, error: undefined as string | undefined }

  async function walk(rootDir: string, dir: string, depth: number): Promise<void> {
    if (depth >= MAX_GUI_WALK_DEPTH || state.error) return
    const entries = await readdir(dir, { withFileTypes: true }).catch(() => [])
    for (const entry of entries) {
      if (state.error) return
      const full = path.join(dir, entry.name)
      const resolved = entry.isSymbolicLink() ? await realpath(full).catch(() => undefined) : full
      if (!resolved || !FSUtil.contains(rootDir, resolved)) continue
      const info = entry.isSymbolicLink() ? await stat(resolved).catch(() => undefined) : undefined
      const isDir = info ? info.isDirectory() : entry.isDirectory()
      if (isDir) {
        if (entry.name.startsWith(".") || entry.name === "node_modules" || entry.name === "target") continue
        const canonDir = entry.isSymbolicLink() ? resolved : await realpath(full).catch(() => undefined)
        if (!canonDir || !FSUtil.contains(rootDir, canonDir) || visited.has(canonDir)) continue
        visited.add(canonDir)
        await walk(rootDir, full, depth + 1)
        continue
      }
      const isFile = info ? info.isFile() : entry.isFile()
      if (!isFile) continue
      const rel = path.relative(rootDir, full).replaceAll("\\", "/")
      if (!isKeptGuiFile(rel)) continue
      if (out.length >= MAX_GUI_FILES) {
        state.error = `plugin folder exceeds ${MAX_GUI_FILES} file limit`
        return
      }
      const fileInfo = info ?? (await stat(resolved).catch(() => undefined))
      if (!fileInfo || !fileInfo.isFile()) continue
      if (fileInfo.size > MAX_GUI_FILE_BYTES) {
        state.error = `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit`
        return
      }
      const bytes = await readFile(resolved).catch(() => undefined)
      if (!bytes) continue
      if (bytes.byteLength > MAX_GUI_FILE_BYTES) {
        state.error = `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit`
        return
      }
      const content = decodeUtf8(bytes)
      if (content === undefined) continue
      const nextTotal = state.totalBytes + bytes.byteLength
      if (nextTotal > MAX_GUI_TOTAL_BYTES) {
        state.error = `plugin folder exceeds ${MAX_GUI_TOTAL_BYTES / (1024 * 1024)} MiB total size limit`
        return
      }
      state.totalBytes = nextTotal
      out.push({ path: rel, content })
    }
  }

  await walk(root, root, 0)
  if (state.error) return { error: state.error }
  out.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0))
  return { files: out }
}

function slotInfo(slot: Slot): Plugin.Info {
  const failure = slot.activation?.failure ?? (slot.error === undefined ? undefined : { error: slot.error })
  return {
    id: slot.plugin.id,
    source: slot.plugin.source ?? { type: "builtin" },
    state: failure === undefined ? { status: "active" } : { status: "failed", ...failure },
    // Built-in and SDK plugins are server parts; a package lists its own parts.
    features: slot.plugin.features ?? { server: true },
  }
}

export const node: LayerNode.Provider<Service, PersistentPty.UnavailableError, typeof Node.tags.values.location> =
  Node.makeLocationNode({
    service: Service,
    layer,
    deps: [PluginHost.requirements],
  })
