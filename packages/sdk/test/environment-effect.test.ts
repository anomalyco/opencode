import { describe, expect, test } from "bun:test"
import { randomBytes } from "node:crypto"
import { makeFiles } from "@opencode/core/environment/index"
import { Identity } from "@opencode/core/machine/identity"
import { Link } from "@opencode/core/machine/link"
import { Instance, type ToWorker } from "@opencode/core/machine/wire"
import { Environment } from "@opencode/schema/environment"
import { Workspace } from "@opencode/schema/workspace"
import { Cause, Effect, Queue, Scope, Stream } from "effect"
import {
  EnvironmentDriver,
  EnvironmentFiles,
  type HostIdentity,
  WorkerTransport,
  WorkspaceProvider,
} from "../src/environment/effect"

const utf8 = new TextDecoder("utf-8", { fatal: true })
const bytes = (value: string) => new TextEncoder().encode(value)

describe("@opencode/sdk/environment/effect", () => {
  test("re-exports canonical schema contracts and curated Effect helpers", () => {
    expect(WorkspaceProvider.Binding).toBe(Workspace.Binding)
    expect(WorkspaceProvider.Error).toBe(Workspace.ProviderError)
    expect(WorkspaceProvider.ProviderNotFound).toBe(Workspace.ProviderNotFound)
    expect(EnvironmentFiles.FileType).toBe(Environment.FileType)
    expect(EnvironmentFiles.NotFound).toBe(Environment.NotFound)
    expect(EnvironmentFiles.WrongKind).toBe(Environment.WrongKind)
    expect(EnvironmentFiles.Failed).toBe(Environment.Failed)
    expect(typeof WorkspaceProvider.define).toBe("function")
    expect(typeof EnvironmentDriver.memory).toBe("function")
    expect(typeof EnvironmentDriver.lazy).toBe("function")
    expect(typeof WorkerTransport.fromWebSocket).toBe("function")
    expect(typeof WorkerTransport.dial).toBe("function")
    expect(typeof WorkerTransport.stdio).toBe("function")
  })

  test("WorkerTransport.dial requires only Scope (no Identity.Service in R)", async () => {
    const homeKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const workerKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const toHome = await Effect.runPromise(Queue.unbounded<Uint8Array, Cause.Done>())
    const toWorker = await Effect.runPromise(Queue.unbounded<Uint8Array, Cause.Done>())
    const hangUp = Effect.all([Queue.end(toHome), Queue.end(toWorker)]).pipe(Effect.asVoid)

    const homeCarrier: Link.Carrier = {
      send: (frame) => Queue.offer(toWorker, new Uint8Array(frame)).pipe(Effect.asVoid),
      receive: Queue.take(toHome).pipe(Effect.mapError(() => new Link.Closed())),
    }
    const workerCarrier: Link.Carrier = {
      send: (frame) => Queue.offer(toHome, new Uint8Array(frame)).pipe(Effect.asVoid),
      receive: Queue.take(toWorker).pipe(Effect.mapError(() => new Link.Closed())),
    }

    const hostIdentity: HostIdentity = {
      publicKey: () => Effect.succeed(homeKey.publicKey),
      sign: (payload) => Effect.succeed(homeKey.sign(payload)),
    }

    // Compile-time proof: WorkerTransport.dial requires only Scope.Scope, never Identity.Service.
    const dialed: Effect.Effect<EnvironmentDriver.Driver, Link.Refused, Scope.Scope> = WorkerTransport.dial(
      Workspace.ID.create(),
      homeCarrier,
      { peerKey: workerKey.publicKey, hostIdentity },
    )

    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          yield* Effect.forkScoped(
            Effect.gen(function* () {
              const linked = yield* Link.connect(workerCarrier, { home: homeKey.publicKey, identity: workerKey })
              linked.send({
                type: "hello",
                protocol: 3,
                os: "linux",
                arch: "x64",
                home: "/workspace",
                shell: "/bin/sh",
                instance: Instance.make(crypto.randomUUID()),
                processes: [],
              })
              yield* Stream.runForEach(linked.messages, (msg: ToWorker) =>
                Effect.sync(() => {
                  if (msg.type === "fs" && msg.call === "stat") {
                    linked.send({
                      type: "fs",
                      req: msg.req,
                      ok: true,
                      result: { type: "file", size: 4, mtimeMs: 1 },
                    })
                  }
                }),
              )
            }).pipe(Effect.ignore),
          )

          const driver = yield* dialed
          const files = makeFiles(driver)
          expect(yield* files.stat("/ok")).toEqual({ type: "file", size: 4, mtimeMs: 1 })
          yield* hangUp
        }),
      ),
    )

    // Memory driver sanity check.
    const mem = EnvironmentDriver.memory()
    await Effect.runPromise(
      Effect.gen(function* () {
        const files = makeFiles(mem)
        yield* files.write("/hello.txt", bytes("effect"))
        expect(utf8.decode((yield* files.read("/hello.txt")).bytes)).toBe("effect")
      }),
    )
  })
})
