export * as HiveHarness from "./harness.js"

import { Hive } from "@opencode/schema/hive"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Option, PubSub, Schema, Semaphore, Stream } from "effect"
import path from "path"
import { Location } from "../location.js"
import { which } from "../util/which.js"
import { AcpProbe } from "../plugin/provider/acp/probe.js"

export interface Interface {
  /** Every known harness, found or not. The first call detects and probes them; later calls use that answer. */
  readonly list: () => Effect.Effect<ReadonlyArray<Hive.Harness>>
  /** Detects and probes again, for example after the user signed in. */
  readonly refresh: () => Effect.Effect<ReadonlyArray<Hive.Harness>>
  /** Emits whenever a refresh changed the list. */
  readonly changes: Stream.Stream<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/HiveHarness") {}

export const prefix = "acp-"

export const providerID = (id: string) => prefix + id

interface Entry {
  readonly id: string
  readonly name: string
  readonly command: string
  readonly args: ReadonlyArray<string>
}

export const builtins: ReadonlyArray<Entry> = [
  { id: "claude", name: "Claude Code", command: "claude-agent-acp", args: [] },
  { id: "antigravity", name: "Antigravity", command: "agy", args: ["acp"] },
  { id: "codex", name: "Codex", command: "codex-acp", args: [] },
  { id: "gemini", name: "Gemini", command: "gemini", args: ["--acp"] },
]

/** The marker every ACP provider carries, so any model picker shows which models run through a harness. */
export const marker = "⇄"

/** Provider name shown to the user, such as "Claude Code ⇄". */
export const displayName = (id: string) => `${builtins.find((entry) => entry.id === id)?.name ?? id} ${marker}`

const decodeSettings = Schema.decodeUnknownOption(Schema.fromJsonString(Hive.Settings))
const isName = Schema.is(Hive.Name)

/** Built-ins, with `settings.harnesses` overriding their command or adding more. Invalid IDs are skipped. */
export function entries(settings: Hive.Settings): ReadonlyArray<Entry> {
  const custom = Object.entries(settings.harnesses ?? {}).filter(([id]) => isName(id))
  const base = builtins.map((entry) => {
    const override = settings.harnesses?.[entry.id]
    return override ? { ...entry, command: override.command, args: override.args ?? entry.args } : entry
  })
  return [
    ...base,
    ...custom
      .filter(([id]) => !builtins.some((entry) => entry.id === id))
      .map(([id, value]) => ({ id, name: id, command: value.command, args: value.args ?? [] })),
  ]
}

export async function readSettings(config: string): Promise<Hive.Settings> {
  const file = Bun.file(path.join(config, "hive", "settings.json"))
  if (!(await file.exists())) return {}
  return Option.getOrElse(decodeSettings(await file.text()), (): Hive.Settings => ({}))
}

/**
 * The executable to run: an absolute command must exist, any other is looked up on PATH with the repo's `which`,
 * which honours PATHEXT, so npm `.cmd` shims (claude-agent-acp, gemini) are found on Windows.
 */
export async function locate(command: string): Promise<string | undefined> {
  if (path.isAbsolute(command)) return (await Bun.file(command).exists()) ? command : undefined
  return which(command) ?? undefined
}

export async function inspect(entry: Entry, cwd: string): Promise<Hive.Harness> {
  const base = { id: entry.id, providerID: providerID(entry.id), command: entry.command, args: entry.args }
  const executable = await locate(entry.command)
  if (!executable) return { ...base, found: false, models: [] }
  const result = await AcpProbe.run({ id: entry.id, command: executable, args: entry.args }, cwd)
  return {
    ...base,
    found: true,
    models: result.models,
    ...(result.mcpHttp === undefined ? {} : { mcpHttp: result.mcpHttp }),
    ...(result.signedIn === undefined ? {} : { signedIn: result.signedIn }),
    ...(result.problem === undefined ? {} : { problem: result.problem }),
  }
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const global = yield* Global.Service
    const location = yield* Location.Service
    const changes = yield* PubSub.unbounded<void>()
    yield* Effect.addFinalizer(() => PubSub.shutdown(changes))
    const lock = Semaphore.makeUnsafe(1)
    const state = { harnesses: undefined as ReadonlyArray<Hive.Harness> | undefined }

    const load = Effect.gen(function* () {
      const found = yield* Effect.promise(async () => {
        const settings = await readSettings(global.config)
        return Promise.all(entries(settings).map((entry) => inspect(entry, location.directory)))
      })
      const previous = state.harnesses
      state.harnesses = found
      if (previous !== undefined && JSON.stringify(previous) !== JSON.stringify(found)) yield* PubSub.publish(changes, undefined)
      return found
    })

    return Service.of({
      list: () =>
        lock.withPermit(Effect.suspend(() => (state.harnesses ? Effect.succeed(state.harnesses) : load))),
      refresh: () => lock.withPermit(load),
      changes: Stream.fromPubSub(changes),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [Global.node, Location.node] })

export { layer }
