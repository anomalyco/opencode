import { expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber, Layer, Queue, Scope, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { SessionSchema } from "@opencode/core/session/schema"
import { Shell } from "@opencode/core/shell"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { daemonShells, until } from "./fixture/shell-daemon"
import { withEnv } from "./fixture/env"
import { hostEnvironmentLayer } from "./fixture/environment"
import { tempGlobalLayer } from "./fixture/global"
import { location, tempLocationLayer } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

it.live("eviction makes progress past an already-removed shell", () =>
  Effect.gen(function* () {
    const completions = yield* Queue.unbounded<Effect.Effect<void>>()
    const environment = Layer.effect(
      Environment.Service,
      Effect.gen(function* () {
        const host = yield* Environment.Service
        const scope = yield* Scope.Scope
        return Environment.Service.of({
          ...host,
          spawner: ChildProcessSpawner.make(() =>
            Effect.gen(function* () {
              const exited = yield* Deferred.make<ExitCode>()
              const observer = yield* Deferred.make<Fiber.Fiber<unknown, unknown>>()
              yield* Queue.offer(
                completions,
                Effect.gen(function* () {
                  yield* Deferred.succeed(exited, ExitCode(0))
                  // Shell.wait resolves before retention runs; join the whole exit handler instead.
                  const fiber = yield* Deferred.await(observer)
                  yield* Fiber.join(fiber).pipe(Effect.orDie)
                }),
              )
              const output = Stream.succeed(Buffer.from("hello"))
              return makeHandle({
                pid: ProcessId(1),
                exitCode: Effect.withFiber((fiber) =>
                  Scope.addFinalizer(scope, Fiber.interrupt(fiber)).pipe(
                    Effect.andThen(Deferred.succeed(observer, fiber)),
                    Effect.andThen(Deferred.await(exited)),
                  ),
                ),
                isRunning: Deferred.isDone(exited).pipe(Effect.map((done) => !done)),
                kill: () => Deferred.succeed(exited, ExitCode(0)).pipe(Effect.asVoid),
                stdin: Sink.drain,
                stdout: output,
                stderr: Stream.empty,
                all: output,
                getInputFd: () => Sink.drain,
                getOutputFd: () => Stream.empty,
                unref: Effect.succeed(Effect.void),
              })
            }),
          ),
        })
      }),
    ).pipe(Layer.provide(hostEnvironmentLayer))

    yield* Effect.gen(function* () {
      const shell = yield* Shell.Service
      const removed = yield* shell.create({ shell: "sh", command: "removed", timeout: 0 })
      const finishRemoved = yield* Queue.take(completions)
      yield* shell.remove(removed.id)
      expect((yield* shell.result(removed)).capture).toBeUndefined()
      yield* finishRemoved

      const complete = Effect.gen(function* () {
        const info = yield* shell.create({ shell: "sh", command: "hello", timeout: 0 })
        const finish = yield* Queue.take(completions)
        yield* finish
        return info
      })
      const oldest = yield* complete
      // Exceed the 25-entry retention cap with the removed ID at the head of exitOrder.
      yield* Effect.forEach(Array.from({ length: 25 }), () => complete, { discard: true })
      expect(yield* shell.get(oldest.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)

      const survivor = yield* complete
      expect(yield* shell.result(survivor)).toMatchObject({
        info: { status: "exited", exit: 0 },
        capture: { output: "hello", truncated: false },
      })
    }).pipe(
      Effect.provide(
        AppNodeBuilder.build(Shell.node, [
          Location.node.replace(tempLocationLayer),
          Global.node.replace(tempGlobalLayer),
          Config.node.replace(Config.testLayer()),
          Environment.node.replace(environment),
          PersistentPty.node.replace(disabledPersistentPtyLayer),
        ]),
      ),
    )
  }),
)

it.live("does not inherit host process.env when creating a shell in a workspace-backed location", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    let capturedEnv: Record<string, string | undefined> | undefined
    yield* Effect.gen(function* () {
      const shell = yield* Shell.Service
      const info = yield* shell.create({ shell: "/bin/sh", command: "printf ok", timeout: 0 }, (invocation) =>
        Effect.sync(() => {
          capturedEnv = { ...invocation.env }
        }),
      )
      expect(yield* shell.result(info)).toMatchObject({
        info: { status: "exited" },
      })
    }).pipe(
      Effect.provide(
        AppNodeBuilder.build(Shell.node, [
          Location.node.replace(
            Layer.succeed(
              Location.Service,
              Location.Service.of(
                location(
                  Location.Ref.make({
                    directory: AbsolutePath.make(tmp.path),
                    workspaceID: Workspace.ID.make("wrk_workspace"),
                  }),
                ),
              ),
            ),
          ),
          Global.node.replace(tempGlobalLayer),
          Config.node.replace(Config.testLayer()),
          Environment.node.replace(
            Layer.effect(
              Environment.Service,
              Effect.gen(function* () {
                const host = yield* Environment.Service
                return Environment.Service.of({
                  ...host,
                  id: Environment.ID.make("wrk_workspace"),
                  local: false,
                })
              }),
            ).pipe(Layer.provide(hostEnvironmentLayer)),
          ),
        ]),
      ),
    )

    expect(process.env.PATH).toBeDefined()
    expect(capturedEnv).toEqual({
      TERM: "dumb",
      NO_COLOR: "1",
      COLORTERM: "",
      PAGER: "cat",
      GIT_PAGER: "cat",
      GH_PAGER: "cat",
      GIT_TERMINAL_PROMPT: "0",
      GIT_EDITOR: ":",
      GIT_SEQUENCE_EDITOR: ":",
      DEBIAN_FRONTEND: "noninteractive",
      CARGO_TERM_PROGRESS_WHEN: "never",
      PIP_NO_INPUT: "1",
      PIP_PROGRESS_BAR: "off",
      OPENCODE_TERMINAL: "1",
    })
  }),
)

it.live("applies non-interactive defaults over process and session env while allowing hook overrides", () =>
  withEnv({ TERM: "xterm-256color", COLORTERM: "truecolor", PAGER: "less -R" }, () =>
    Effect.gen(function* () {
      const env = yield* daemonShells()
      yield* Effect.scoped(
        Effect.gen(function* () {
          const shell = yield* Shell.Service
          const environments = yield* SessionEnvironment.Service
          const hooks = yield* PluginHooks.Service
          const sessionID = SessionSchema.ID.create()

          yield* shell.create({ shell: "/bin/sh", command: "printf ok", timeout: 0 })

          yield* environments.set(sessionID, {
            TERM: "screen-256color",
            COLORTERM: "24bit",
            PAGER: "most",
            GIT_PAGER: "delta",
            OPENCODE_CUSTOM_SESSION_VAR: "preserved",
          })
          yield* shell.create({
            shell: "/bin/sh",
            command: "printf ok",
            timeout: 0,
            metadata: { sessionID },
          })

          yield* hooks.register("shell", "create.before", (invocation) =>
            Effect.sync(() => {
              invocation.env.TERM = "xterm-256color"
              invocation.env.PAGER = "less"
              delete invocation.env.NO_COLOR
            }),
          )
          yield* shell.create({
            shell: "/bin/sh",
            command: "printf ok",
            timeout: 0,
            metadata: { sessionID },
          })

          const [fromProcess, fromSession, fromHook] = env.created()
          expect(fromProcess?.env).toMatchObject({
            TERM: "dumb",
            NO_COLOR: "1",
            COLORTERM: "",
            PAGER: "cat",
            GIT_PAGER: "cat",
            GH_PAGER: "cat",
            GIT_TERMINAL_PROMPT: "0",
            GIT_EDITOR: ":",
            GIT_SEQUENCE_EDITOR: ":",
            DEBIAN_FRONTEND: "noninteractive",
            CARGO_TERM_PROGRESS_WHEN: "never",
            PIP_NO_INPUT: "1",
            PIP_PROGRESS_BAR: "off",
            OPENCODE_TERMINAL: "1",
          })
          expect(fromSession?.env).toEqual({
            OPENCODE_CUSTOM_SESSION_VAR: "preserved",
            TERM: "dumb",
            NO_COLOR: "1",
            COLORTERM: "",
            PAGER: "cat",
            GIT_PAGER: "cat",
            GH_PAGER: "cat",
            GIT_TERMINAL_PROMPT: "0",
            GIT_EDITOR: ":",
            GIT_SEQUENCE_EDITOR: ":",
            DEBIAN_FRONTEND: "noninteractive",
            CARGO_TERM_PROGRESS_WHEN: "never",
            PIP_NO_INPUT: "1",
            PIP_PROGRESS_BAR: "off",
            OPENCODE_TERMINAL: "1",
          })
          expect(fromHook?.env).toMatchObject({
            OPENCODE_CUSTOM_SESSION_VAR: "preserved",
            TERM: "xterm-256color",
            PAGER: "less",
            GIT_PAGER: "cat",
          })
          expect(fromHook?.env).not.toHaveProperty("NO_COLOR")
        }).pipe(
          Effect.provide(
            AppNodeBuilder.build(LayerNode.group([Shell.node, PluginHooks.node, SessionEnvironment.node]), [
              Location.node.replace(
                Layer.succeed(
                  Location.Service,
                  Location.Service.of(location(Location.Ref.make({ directory: AbsolutePath.make(env.directory) }))),
                ),
              ),
              Global.node.replace(env.global),
              Config.node.replace(Config.testLayer()),
              Environment.node.replace(hostEnvironmentLayer),
              PersistentPty.node.replace(Layer.succeed(PersistentPty.Service, env.pty)),
            ]),
          ),
        ),
      )
    }),
  ),
)

// A suspended Code Mode call or a call waiting across a restart has not read its command's result yet, so the
// exited cap must not take it from under them.
it.live("keeps a retained shell past the exited limit until it is released", () =>
  Effect.gen(function* () {
    const env = yield* daemonShells()
    yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        const complete = Effect.fnUntraced(function* (retain?: boolean) {
          const info = yield* shell.create({
            shell: "/bin/sh",
            command: "echo hello",
            timeout: 0,
            ...(retain ? { retain: true } : {}),
          })
          const id = env.created().length
          env.daemon.output(id, "hello\n")
          env.daemon.exit(id, 0)
          yield* shell.wait(info.id)
          return info
        })

        const retained = yield* complete(true)
        const others = yield* Effect.forEach(Array.from({ length: 26 }), () => complete())
        // 26 unretained shells passed the cap: the oldest of them went, the retained one did not.
        yield* until(() => !env.daemon.processes.some((process) => process.id === 2))
        expect(yield* shell.get(others[0]!.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
        expect(yield* shell.result(retained)).toMatchObject({
          info: { status: "exited", exit: 0 },
          capture: { output: "hello\n", truncated: false },
        })

        // Once released it counts again, and it is older than every shell after it.
        yield* shell.release(retained.id)
        expect(yield* shell.get(retained.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
      }),
    )
  }),
)

it.live("keeps a retained shell and its flag across a server restart", () =>
  Effect.gen(function* () {
    const env = yield* daemonShells()
    const retained = yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        const info = yield* shell.create({ shell: "/bin/sh", command: "echo kept", timeout: 0, retain: true })
        const id = env.created().length
        env.daemon.output(id, "kept\n")
        env.daemon.exit(id, 0)
        yield* shell.wait(info.id)
        return info
      }),
    )
    // The next server takes the finished command back from the daemon with its retained flag.
    yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        expect(yield* shell.result(retained)).toMatchObject({
          info: { status: "exited", exit: 0 },
          capture: { output: "kept\n", truncated: false },
        })
        yield* Effect.forEach(
          Array.from({ length: 26 }),
          () =>
            Effect.gen(function* () {
              const info = yield* shell.create({ shell: "/bin/sh", command: "echo later", timeout: 0 })
              const id = env.created().length
              env.daemon.exit(id, 0)
              yield* shell.wait(info.id)
            }),
          { discard: true },
        )
        yield* until(() => !env.daemon.processes.some((process) => process.id === 2))
        expect(yield* shell.get(retained.id)).toMatchObject({ status: "exited" })
        expect((yield* shell.result(retained)).capture).toMatchObject({ output: "kept\n" })

        yield* shell.release(retained.id)
        expect(yield* shell.get(retained.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
      }),
    )
  }),
)

const exitedShells = (env: Effect.Success<ReturnType<typeof daemonShells>>, shell: Shell.Interface) =>
  Effect.fnUntraced(function* (retain?: boolean) {
    const info = yield* shell.create({
      shell: "/bin/sh",
      command: "echo hello",
      timeout: 0,
      ...(retain ? { retain: true } : {}),
    })
    const id = env.created().length
    env.daemon.exit(id, 0)
    yield* shell.wait(info.id)
    return info
  })

it.live("keeps up to 25 exited shells and evicts only the oldest past them", () =>
  Effect.gen(function* () {
    const env = yield* daemonShells()
    yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        const complete = exitedShells(env, shell)
        const infos = yield* Effect.forEach(Array.from({ length: 25 }), () => complete())
        const last = yield* complete()
        // Eviction runs after an exit's waiters resolve, so wait for the 26th exit to take the oldest.
        yield* until(shell.get(infos[0]!.id).pipe(Effect.exit, Effect.map(Exit.isFailure)))
        // With 13 to 25 exited shells, none went before it.
        for (const info of [...infos.slice(1), last])
          expect(yield* shell.get(info.id)).toMatchObject({ status: "exited" })
      }),
    )
  }),
)

it.live("adopts 24 unretained and 1 retained exited shell without evicting any", () =>
  Effect.gen(function* () {
    const env = yield* daemonShells()
    const infos = yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        const complete = exitedShells(env, shell)
        const retained = yield* complete(true)
        return [retained, ...(yield* Effect.forEach(Array.from({ length: 24 }), () => complete()))]
      }),
    )
    yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        for (const info of infos) expect(yield* shell.get(info.id)).toMatchObject({ status: "exited" })
      }),
    )
  }),
)

it.live("saves a release interrupted while it stores, so a restart does not keep the shell", () =>
  Effect.gen(function* () {
    const env = yield* daemonShells()
    const saved = () => env.daemon.processes[0]?.pipe?.metadata.retain === undefined
    const retained = yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        const info = yield* exitedShells(env, shell)(true)
        // Interrupted as soon as it starts to save, like a job cancelled during a user's stop.
        const released = yield* shell.release(info.id).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Fiber.interrupt(released)
        yield* until(saved)
        return info
      }),
    )
    yield* env.withShell(env.directory, (shell) =>
      Effect.gen(function* () {
        // Released, so 25 newer unretained shells take it past the cap.
        yield* Effect.forEach(Array.from({ length: 25 }), () => exitedShells(env, shell)(), { discard: true })
        yield* until(shell.get(retained.id).pipe(Effect.exit, Effect.map(Exit.isFailure)))
      }),
    )
  }),
)
