import { describe, expect } from "bun:test"
import { Effect, Layer, PlatformError, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { WorkspaceConnector } from "@opencode/core/environment/workspace-connector"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Workspace } from "@opencode/core/workspace"
import { Hash } from "@opencode/util/hash"
import { testEffect } from "./lib/effect"

const workspaceID = Workspace.ID.make("wrk_test")
const ref = { directory: AbsolutePath.make("/repo/packages/app"), workspaceID }
const projectLayer = Layer.succeed(
  Project.Service,
  Project.Service.of({
    list: () => Effect.succeed([]),
    update: () => Effect.die("not implemented"),
    activate: () => Effect.void,
    sweep: () => Effect.void,
    resolve: () =>
      Effect.succeed({
        id: Project.ID.make("project"),
        directory: AbsolutePath.make("/repo"),
        canonical: AbsolutePath.make("/main/repo"),
        vcs: { type: "git", store: AbsolutePath.make("/repo/.git") },
      }),
  }),
)
const it = testEffect(AppNodeBuilder.build(Location.boundNode(ref), [Project.node.replace(projectLayer)]))

describe("Location", () => {
  it.effect("resolves the current project and vcs information", () =>
    Effect.gen(function* () {
      const location = yield* Location.Service

      expect(location.directory).toBe(AbsolutePath.make("/repo/packages/app"))
      expect(location.workspaceID).toBe(workspaceID)
      expect(location.project.id).toBe(Project.ID.make("project"))
      expect(location.project.directory).toBe(AbsolutePath.make("/repo"))
      expect(location.project.canonical).toBe(AbsolutePath.make("/main/repo"))
      expect(location.vcs).toEqual({
        type: "git",
        store: AbsolutePath.make("/repo/.git"),
      })
    }),
  )

  it.effect("does not probe host git metadata when binding a remote workspace location", () =>
    Effect.gen(function* () {
      const remoteRef = { directory: AbsolutePath.make(import.meta.dir), workspaceID }
      const location = yield* Location.Service.pipe(Effect.provide(AppNodeBuilder.build(Location.boundNode(remoteRef))))

      expect(location.directory).toBe(remoteRef.directory)
      expect(location.workspaceID).toBe(workspaceID)
      expect(location.project.directory).toBe(remoteRef.directory)
      expect(location.project.canonical).toBe(remoteRef.directory)
      expect(location.vcs).toBeUndefined()
    }),
  )

  it.effect("resolves git project identity inside a connected remote workspace", () =>
    Effect.gen(function* () {
      const remoteRef = { directory: AbsolutePath.make("/workspace/repo/packages/app"), workspaceID }
      const spawner = ChildProcessSpawner.make((command) => {
        if (command._tag !== "StandardCommand") {
          return Effect.fail(PlatformError.systemError({ _tag: "Unknown", module: "Test", method: "spawn" }))
        }
        const stdout =
          command.args[0] === "rev-parse"
            ? "/workspace/repo\n"
            : command.args[0] === "remote"
              ? "https://github.com/Owner/Repo.git\n"
              : ""
        const exitCode = stdout ? 0 : 1
        return Effect.succeed(
          makeHandle({
            pid: ProcessId(1),
            exitCode: Effect.succeed(ExitCode(exitCode)),
            exitStatus: Effect.succeed({ _tag: "Exited", code: ExitCode(exitCode) }),
            isRunning: Effect.succeed(false),
            kill: () => Effect.void,
            unref: Effect.succeed(Effect.void),
            stdin: Sink.drain,
            stdout: stdout ? Stream.make(new TextEncoder().encode(stdout)) : Stream.empty,
            stderr: Stream.empty,
            all: Stream.empty,
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
          }),
        )
      })
      const connector = WorkspaceConnector.node.replace(
        Layer.succeed(
          WorkspaceConnector.Service,
          WorkspaceConnector.Service.of({
            connect: () => Effect.succeed({ spawner }),
            connected: () => Effect.succeed(true),
          }),
        ),
      )
      const location = yield* Location.Service.pipe(
        Effect.provide(AppNodeBuilder.build(Location.boundNode(remoteRef), [connector])),
      )

      expect(location.directory).toBe(remoteRef.directory)
      expect(location.workspaceID).toBe(workspaceID)
      expect(location.project).toEqual({
        id: Project.ID.make(Hash.fast("git-remote:github.com/owner/repo")),
        directory: AbsolutePath.make("/workspace/repo"),
        canonical: AbsolutePath.make("/workspace/repo"),
      })
      expect(location.vcs).toBeUndefined()
    }),
  )
})
