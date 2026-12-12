export * as MachineTools from "./machine.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { randomUUID } from "node:crypto"
import { Effect, Exit, Schema, Stream } from "effect"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { FileWrite } from "../../file-write.js"
import { Flag } from "../../flag.js"
import { Machines } from "../../machine/machines.js"
import { Permission } from "../../permission.js"
import { Workspace } from "../../workspace.js"

const ListOutput = Schema.Struct({ machines: Schema.Array(Machines.Info) })

const FileInput = Schema.Struct({
  from: Schema.String.annotate({
    description:
      "The file to read: a machine path such as `gpu:~/data.bin`, or on this server such as `/tmp/data.bin`.",
  }),
  to: Schema.String.annotate({
    description:
      "Where it goes: on a machine such as `pro:/srv/data.bin`, or on this server such as `/tmp/data.bin` (or `local:~/data.bin`). Its directory must exist; a file there is replaced.",
  }),
})
const FileOutput = Schema.Struct({ from: Schema.String, to: Schema.String })

const PortNumber = Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65_535 }))
const Port = Schema.Struct({ machine: Machines.Name, port: PortNumber })
const ForwardInput = Schema.Struct({
  from: Schema.Struct({
    machine: Schema.Union([Machines.Name, Schema.Literal(Environment.localID)]),
    port: PortNumber,
  }).annotate({ description: "The machine, or this server as `local`, and the loopback port to listen on" }),
  to: Port.annotate({ description: "The machine and loopback port each connection reaches" }),
})
const ForwardOutput = Schema.Struct({ id: Schema.String })
const UnforwardInput = Schema.Struct({
  id: Schema.String.annotate({ description: "The id `machine.forward` returned" }),
})
const UnforwardOutput = Schema.Struct({ removed: Schema.Boolean })

export const Plugin = {
  id: "opencode.tool.machine",
  effect: Effect.fn("MachineTools.Plugin")(function* (ctx: Context) {
    const environment = yield* Environment.Service
    const machines = yield* Machines.Service
    const access = yield* FileAccess.Service
    const fileWrite = yield* FileWrite.Service
    const permission = yield* Permission.Service
    if (!(yield* Flag.enabled("machines")) || environment.id !== Environment.localID) return

    // Copies a file between two machines directly, or between one machine and this server through the server, with the
    // approvals the file tools ask for: read on the source and edit on the target, and for a move edit on the source too,
    // which is removed once the copy is written.
    const transfer = (input: typeof FileInput.Type, context: FileAccess.Invocation, move: boolean) =>
      Effect.gen(function* () {
        const source = yield* access.resolve({ path: input.from, kind: "file" })
        const target = yield* access.resolve({ path: input.to, kind: "file" })
        if (!source.machine && !target.machine)
          return yield* new ToolFailure({
            message: "At least one path must be on a machine, such as `gpu:~/file`.",
          })
        if (!source.environment.available || !target.environment.available)
          return yield* new ToolFailure({
            message: "This server has no local filesystem; both paths must be on machines.",
          })
        if (source.environment.id === target.environment.id)
          return yield* new ToolFailure({
            message:
              "Source and destination must be on different machines (or one on this server); use the shell tool to copy or move files within one machine.",
          })
        yield* access.authorizeExternal([source, target], context)
        yield* permission.assert({
          action: "read",
          resources: [source.resource],
          save: [FileAccess.always(source)],
          ...Permission.invocation(context),
        })
        yield* fileWrite.authorize(target, context)
        if (move) yield* fileWrite.authorize(source, context)
        const result = {
          output: { from: source.resource, to: target.resource },
          content: `${move ? "Moved" : "Copied"} ${source.resource} to ${target.resource}.`,
        }
        // Two paired workers transfer directly; a workspace sandbox is not a machine on this home, so a transfer with
        // one streams through the server instead.
        if (
          source.machine !== undefined &&
          target.machine !== undefined &&
          !Workspace.isID(source.machine) &&
          !Workspace.isID(target.machine)
        ) {
          yield* machines.copy(
            { machine: source.machine, path: source.absolute },
            { machine: target.machine, path: target.absolute },
          )
          if (move) yield* source.environment.files.remove(source.absolute)
          return result
        }
        yield* relayCopy(source, target, move)
        return result
      }).pipe(
        Effect.mapError((error) =>
          error instanceof ToolFailure
            ? error
            : new ToolFailure({ message: `Unable to ${move ? "move" : "copy"} ${input.from} to ${input.to}`, error }),
        ),
      )

    // Streams a file through this server in chunks, writing a sibling temporary file and moving it into place only once
    // every byte arrived, so a failure or interruption never corrupts an existing destination or leaves partial output.
    // Every target write/append/move is uninterruptible so an outstanding call finishes before onExit removes the temp file.
    const relayCopy = (source: FileAccess.Target, target: FileAccess.Target, move: boolean) =>
      Effect.gen(function* () {
        const sourceKind = yield* Environment.typeFollowing(source.environment.files, source.absolute)
        if (sourceKind !== "file")
          return yield* new ToolFailure({ message: `Source ${source.resource} is a ${sourceKind}, not a file.` })
        const directory = target.environment.path.dirname(target.absolute)
        const directoryKind = yield* Environment.typeFollowing(target.environment.files, directory).pipe(
          Effect.catchTag("Environment.NotFound", () => Effect.succeed(undefined)),
        )
        if (directoryKind !== "directory")
          return yield* new ToolFailure({ message: `Destination directory for ${target.resource} does not exist.` })
        const targetKind = yield* Environment.typeFollowing(target.environment.files, target.absolute).pipe(
          Effect.catchTag("Environment.NotFound", () => Effect.succeed(undefined)),
        )
        if (targetKind === "directory")
          return yield* new ToolFailure({ message: `Destination ${target.resource} is a directory, not a file.` })
        const policy = machines.transferPolicy({ source: source.machine, target: target.machine })
        const readChunk = (offset: number, length: number) =>
          policy.gateRead(
            Effect.map(source.environment.files.read(source.absolute, { offset, length }), (result) => result.bytes),
          )
        // Non-relayed remote sources pipeline up to 3x 1 MiB reads in order (capped at 3 MiB in flight) to keep
        // direct Iroh and WebSocket pipes busy; relayed or local sources paginate dynamically per chunk.
        const nonRelayedRemote = source.machine !== undefined && !policy.relayed()
        const sourceStream = target.environment.files.writeStream ? source.environment.files.stream : undefined
        const chunks = sourceStream
          ? sourceStream(source.absolute)
          : nonRelayedRemote
            ? Environment.readAhead(undefined, readChunk, 3 * 1024 * 1024, policy.chunkBytes)
            : Environment.paginate(undefined, policy.chunkBytes, readChunk)
        if (target.environment.files.writeStream) {
          const write = policy.gateWrite(target.environment.files.writeStream(target.absolute, chunks))
          yield* sourceStream ? policy.gateRead(write) : write
          if (move) yield* source.environment.files.remove(source.absolute)
          return
        }
        const temporary = target.environment.path.join(directory, `.opencode-copy-${randomUUID()}.tmp`)
        let created = false
        let moved = false
        const writeChunk = (bytes: Uint8Array) =>
          policy.gateWrite(
            Effect.uninterruptible(
              Effect.suspend(() => {
                const write = created
                  ? target.environment.files.append(temporary, bytes)
                  : target.environment.files.write(temporary, bytes)
                created = true
                return write
              }),
            ),
          )
        yield* Effect.gen(function* () {
          yield* Stream.runForEach(chunks, writeChunk)
          if (!created) {
            yield* Effect.uninterruptible(
              Effect.suspend(() => {
                created = true
                return target.environment.files.write(temporary, new Uint8Array(0))
              }),
            )
          }
          yield* Effect.uninterruptible(
            target.environment.files
              .move(temporary, target.absolute)
              .pipe(Effect.tap(() => Effect.sync(() => void (moved = true)))),
          )
        }).pipe(
          Effect.onExit((exit) =>
            Exit.isFailure(exit) && created && !moved
              ? target.environment.files.remove(temporary).pipe(Effect.ignore)
              : Effect.void,
          ),
        )
        if (move) yield* source.environment.files.remove(source.absolute)
      })

    // Registered even with no machines, so adding the first one mid-session leaves the tool catalog as it was.
    yield* ctx.tool
      .transform((editor) => {
        editor.namespace({
          name: "machine",
          description:
            "The other computers this server can work on. See which machines exist and which are connected, to pick one or to run the same thing on several. Use a machine by naming it in a path, such as `gpu:~/project`, for the file tools or as the shell tool's workdir. Copy or move a file between two machines, or between a machine and this server (an unprefixed path, or `local:...`), or map a port on one machine or this server to a port on another machine. Two machines connect to each other directly for a transfer; a transfer with this server streams through the server.",
        })
        editor.add({
          name: "list",
          description:
            "List the machines: each one's name (`id`) and `status`: `online` with its system, chip and worker version (`os`, `arch`, `version`), `offline`, `unpaired` while it is still waiting to join, or `incompatible` with the `reason` its worker was refused.",
          input: Schema.Struct({}),
          output: ListOutput,
          options: { namespace: "machine", codemode: { idempotent: true } },
          execute: () => Effect.map(machines.list(), (list) => ({ output: { machines: list } })),
        })
        editor.add({
          name: "copy",
          description:
            "Copy one file between two machines, or between a machine and this server. A path names a machine (`gpu:~/data.bin`) or this server (`/tmp/data.bin`, `local:~/data.bin`); two machines transfer directly, while a transfer with this server streams through the server. Only single files, not directories.",
          input: FileInput,
          output: FileOutput,
          options: { namespace: "machine", codemode: true },
          execute: (input, context) => transfer(input, context, false),
        })
        editor.add({
          name: "move",
          description:
            "Move one file between two machines, or between a machine and this server. A path names a machine (`gpu:~/data.bin`) or this server (`/tmp/data.bin`, `local:~/data.bin`); two machines transfer directly, while a transfer with this server streams through the server. The source is removed once the copy is written. Only single files, not directories.",
          input: FileInput,
          output: FileOutput,
          options: { namespace: "machine", codemode: true },
          execute: (input, context) => transfer(input, context, true),
        })
        editor.add({
          name: "forward",
          description:
            'Map a loopback port on one machine to a loopback port on another: each connection to `from` reaches `to`, directly between the two machines, until `machine.unforward` or either machine disconnects. `from` may also be this server (`{ machine: "local", port }`): it listens on loopback only (127.0.0.1 and ::1) and each connection goes through its link to `to`, until `machine.unforward` or `to` disconnects. Returns the forward\'s id.',
          input: ForwardInput,
          output: ForwardOutput,
          options: { namespace: "machine", codemode: true },
          execute: (input, context) =>
            Effect.gen(function* () {
              if (input.from.machine === Environment.localID && !environment.local)
                return yield* new ToolFailure({
                  message: "This server cannot listen on ports; forward from a machine instead.",
                })
              const from = `${input.from.machine}:${input.from.port}`
              const to = `${input.to.machine}:${input.to.port}`
              yield* permission.assert({
                action: "machine_forward",
                resources: [`${from} ${to}`],
                save: [`${from} ${to}`],
                ...Permission.invocation(context),
              })
              const id = yield* machines.forward(
                { machine: Environment.ID.make(input.from.machine), port: input.from.port },
                { machine: Environment.ID.make(input.to.machine), port: input.to.port },
              )
              return { output: { id }, content: `Forwarding ${from} to ${to} (${id}).` }
            }).pipe(Effect.mapError((error) => new ToolFailure({ message: "Unable to forward the port", error }))),
        })
        editor.add({
          name: "unforward",
          description: "End a forward `machine.forward` started.",
          input: UnforwardInput,
          output: UnforwardOutput,
          options: { namespace: "machine", codemode: true },
          execute: (input) => Effect.map(machines.unforward(input.id), (removed) => ({ output: { removed } })),
        })
      })
      .pipe(Effect.orDie)
  }),
}
