export * as MachineInstructions from "./instructions.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Schema } from "effect"
import { Environment } from "../environment/index.js"
import { Flag } from "../flag.js"
import { Instructions } from "../instructions/index.js"
import { Machines } from "./machines.js"

// An online and an offline machine are one entry, so a connection that drops and returns appends nothing; a call on an
// offline machine says so. Only a machine that needs someone to act, one not yet joined or refused, is listed apart.
const Entry = Schema.Struct({ name: Schema.String, availability: Schema.Literals(["usable", "needs-you"]) })
type Entry = typeof Entry.Type

const NEEDS_YOU = "can't be used until someone acts on that machine or this server"

const named = (entries: ReadonlyArray<Entry>, availability: Entry["availability"]) =>
  entries.filter((entry) => entry.availability === availability).map((entry) => entry.name)

const render = (entries: ReadonlyArray<Entry>) => {
  const usable = named(entries, "usable")
  const blocked = named(entries, "needs-you")
  return [
    ...(usable.length === 0
      ? []
      : [
          `Other machines are available: ${usable.join(", ")}.`,
          `Name one in a path, as in ${usable[0]}:/work/file, for the read, write, edit and patch tools, and as the shell tool's workdir to run a command there. Commands run there in that machine's shell, or \`sh\` when none is named; keep commands POSIX-compatible unless the shell is known. Only these listed machines can be named in paths; use the shell tool (such as ssh) for any other host. A machine path is absolute or starts with ~/ for that machine's home. grep and glob cannot search another machine; run a search command there with the shell tool instead. A machine may be offline; the tool says so when it is.`,
        ]),
    ...(blocked.length === 0 ? [] : [`These machines ${NEEDS_YOU}: ${blocked.join(", ")}.`]),
  ].join("\n")
}

const REPLACED = "The available machines have changed. This list supersedes the previous available machines list."

const delta = Instructions.listUpdate<Entry>({
  key: (entry) => entry.name,
  changed: (previous, current) => previous.availability !== current.availability,
  entries: (entries) =>
    entries.map((entry) => (entry.availability === "usable" ? entry.name : `${entry.name} (${NEEDS_YOU})`)),
  render,
  text: {
    replaced: REPLACED,
    added: "New machines are available in addition to those previously listed:",
    changed:
      "The following machines have changed. Each entry replaces the previously listed machine with the same name:",
    removed: (names) => `The following machines are no longer available and must not be used: ${names}.`,
  },
})

// A session that has had no usable machine was never told how to name one in a path, so the first usable machine
// restates the whole list.
const update = (previous: ReadonlyArray<Entry>, current: ReadonlyArray<Entry>) =>
  named(previous, "usable").length === 0 && named(current, "usable").length > 0
    ? [REPLACED, render(current)].join("\n")
    : delta(previous, current)

export interface Interface {
  /** Lists the machines a tool path can name, when the `machines` flag is on. */
  readonly load: () => Effect.Effect<Instructions.List>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/MachineInstructions") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    const flags = yield* Flag.Service
    const machines = yield* Machines.Service

    return Service.of({
      load: Effect.fn("MachineInstructions.load")(function* () {
        const enabled = environment.id === Environment.localID && (yield* flags.enabled("machines"))
        const entries = enabled
          ? (yield* machines.list())
              .map(
                (machine): Entry => ({
                  name: machine.id,
                  availability:
                    machine.status.type === "unpaired" || machine.status.type === "incompatible"
                      ? "needs-you"
                      : "usable",
                }),
              )
              .toSorted((left, right) => left.name.localeCompare(right.name))
          : []
        return Instructions.make<ReadonlyArray<Entry>>({
          // v2: the stored value went from names to entries, and an old one does not decode as the new.
          key: Instructions.Key.make("core/machines/v2"),
          codec: Schema.toCodecJson(Schema.Array(Entry)),
          read: Effect.succeed(entries.length > 0 ? entries : Instructions.removed),
          render: {
            initial: render,
            changed: update,
            removed: () => "Other machines are no longer available. Do not use any previously listed machine.",
          },
        })
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Environment.node, Flag.node, Machines.node],
})
