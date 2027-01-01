import { InMemoryTransport, deserializeMessage, serializeMessage } from "@modelcontextprotocol/client"
import { Server } from "@modelcontextprotocol/server"
import { Environment } from "@opencode/core/environment/index"
import { Cause, Deferred, Effect, Exit, Layer, Queue, Sink, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"

// A real MCP stdio conversation behind an in-process spawner. The test can crash the server, hold the next spawn,
// or make it fail without waiting on real processes or timers.
export function fakeStdio() {
  const state = {
    spawns: 0,
    gate: undefined as Deferred.Deferred<void> | undefined,
    broken: undefined as string | undefined,
    exit: (code: number, stderr?: string) => {
      void code
      void stderr
    },
  }
  const encoder = new TextEncoder()
  const spawn = (command: ChildProcess.Command) =>
    Effect.gen(function* () {
      state.spawns += 1
      const gate = state.gate
      state.gate = undefined
      if (gate) yield* Deferred.await(gate)
      const stdout = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      const stderr = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      const exited = Deferred.makeUnsafe<ExitCode>()
      const exit = (code: number, output?: string) => {
        if (output) Queue.offerUnsafe(stderr, encoder.encode(output))
        Queue.endUnsafe(stderr)
        Queue.endUnsafe(stdout)
        Deferred.doneUnsafe(exited, Exit.succeed(ExitCode(code)))
      }
      const handle = makeHandle({
        pid: ProcessId(state.spawns),
        exitCode: Deferred.await(exited),
        exitStatus: Deferred.await(exited).pipe(Effect.map((code) => ({ _tag: "Exited" as const, code }))),
        isRunning: Deferred.isDone(exited).pipe(Effect.map((done) => !done)),
        kill: () => Effect.sync(() => exit(143)),
        stdin: Sink.drain,
        stdout: Stream.fromQueue(stdout),
        stderr: Stream.fromQueue(stderr),
        all: Stream.never,
        getInputFd: () => Sink.drain,
        getOutputFd: () => Stream.empty,
        unref: Effect.succeed(Effect.void),
      })
      if (state.broken !== undefined) {
        exit(1, state.broken)
        return handle
      }
      const protocol = new Server(
        { name: "fake", version: "1.0.0" },
        { capabilities: { tools: {} }, instructions: "Call echo to check the server." },
      )
      protocol.setRequestHandler("tools/list", () =>
        // Key order and the extra top-level `title` as Python (pydantic) servers send them.
        Promise.resolve({
          tools: [{ name: "echo", inputSchema: { properties: {}, title: "echoArguments", type: "object" as const } }],
        }),
      )
      protocol.setRequestHandler("tools/call", () =>
        Promise.resolve({ content: [{ type: "text" as const, text: "ok" }] }),
      )
      const [client, server] = InMemoryTransport.createLinkedPair()
      client.onmessage = (message) => Queue.offerUnsafe(stdout, encoder.encode(serializeMessage(message)))
      yield* Effect.promise(() => protocol.connect(server))
      yield* Effect.promise(() => client.start())
      state.exit = (code, output) => {
        exit(code, output)
        void protocol.close()
      }
      const input = ChildProcess.isStandardCommand(command) ? command.options.stdin : undefined
      const stdin =
        typeof input === "object" && "stream" in input && typeof input.stream === "object" ? input.stream : Stream.empty
      yield* stdin.pipe(
        Stream.decodeText(),
        Stream.splitLines,
        Stream.runForEach((line) => Effect.promise(() => client.send(deserializeMessage(line)))),
        Effect.ignore,
        Effect.ensuring(Effect.sync(() => exit(0))),
        Effect.forkDetach,
      )
      return handle
    })
  return {
    state,
    environment: Layer.succeed(Environment.Service, Environment.local(ChildProcessSpawner.make(spawn))),
  }
}
