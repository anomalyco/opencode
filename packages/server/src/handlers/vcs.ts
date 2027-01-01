import { Vcs } from "@opencode/core/vcs"
import { VcsGitPlugin } from "@opencode/core/plugin/vcs/git"
import { VcsHgPlugin } from "@opencode/core/plugin/vcs/hg"
import { EnvironmentHost } from "@opencode/core/environment/host"
import { FileSystem } from "@opencode/core/filesystem"
import { Project } from "@opencode/core/project"
import { Worktree } from "@opencode/core/worktree"
import { Bus } from "@opencode/core/bus"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { ConflictError, InvalidRequestError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { VcsInitNotSupportedError } from "@opencode/protocol/groups/vcs"
import { FSUtil } from "@opencode/util/fs-util"
import { AppProcess } from "@opencode/util/process"
import { Context, Effect, Option } from "effect"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Api } from "../api"
import { locationErrors, requestRef, response } from "../location"

export const VcsHandler = HttpApiBuilder.group(Api, "server.vcs", (handlers) =>
  Effect.gen(function* () {
    const project = yield* Project.Service
    const bus = yield* Bus.Service
    const locations = yield* LocationServiceMap.Service
    const host = yield* EnvironmentHost.Service
    const fs = yield* FSUtil.Service
    const processes = yield* AppProcess.Service
    return handlers
      .handle("vcs.init", (ctx) =>
        Effect.gen(function* () {
          const location = yield* Location.Service
          const directory = location.project.directory
          const providerID = ctx.query.provider ?? "git"
          const vcs = yield* Vcs.Service
          yield* vcs.initialize(providerID).pipe(
            Effect.mapError((error) => {
              if (error.kind === "missing")
                return new InvalidRequestError({ message: "Project directory does not exist", field: "location" })
              if (error.kind === "conflict")
                return new ConflictError({ message: "Project already has version control", resource: directory })
              if (error.kind === "unknown")
                return new InvalidRequestError({
                  message: "Unknown VCS provider",
                  field: "provider",
                })
              if (error.kind === "unsupported")
                return new VcsInitNotSupportedError({
                  providerID,
                  message: "VCS provider does not support initialization",
                })
              return new ServiceUnavailableError({ service: providerID, message: "VCS initialization failed" })
            }),
          )
          const resolved = yield* project.resolve(directory, {
            local: location.workspaceID === undefined,
            workspaceID: location.workspaceID,
          })
          if (!resolved.vcs)
            return yield* new ServiceUnavailableError({ service: providerID, message: "VCS initialization failed" })
          yield* locations.invalidate(
            Location.Ref.make({ directory: location.directory, workspaceID: location.workspaceID }),
          )
          yield* bus.publish(Worktree.Event.Updated, { projectID: resolved.id })
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle("vcs.get", (ctx) =>
        Effect.scoped(
          Effect.gen(function* () {
            const ref = requestRef(ctx.request)
            const cached = yield* locations.contextEffectOption(ref).pipe(locationErrors)
            if (Option.isSome(cached)) {
              const location = Context.get(cached.value, Location.Service)
              const vcs = Context.get(cached.value, Vcs.Service)
              return {
                location: new Location.Info({
                  directory: location.directory,
                  project: location.project,
                }),
                data: yield* vcs.info(),
              }
            }
            const local = ref.workspaceID === undefined && host.available
            if (local) {
              yield* FileSystem.verifyDirectory(fs, ref.directory).pipe(
                locationErrors,
                Effect.catchTag("FileSystem.DirectoryAccessDeniedError", (error) => Effect.die(error)),
              )
            }
            const resolved = yield* project.resolve(ref.directory, {
              persist: false,
              local,
              workspaceID: ref.workspaceID,
            })
            const data: Vcs.Info = !local
              ? { branch: {} }
              : resolved.vcs?.type === "git"
                ? yield* VcsGitPlugin.info(processes, ref.directory)
                : resolved.vcs?.type === "hg"
                  ? yield* VcsHgPlugin.info(processes, resolved.directory)
                  : { branch: {} }
            return {
              location: new Location.Info({
                directory: ref.directory,
                project: { id: resolved.id, directory: resolved.directory, canonical: resolved.canonical },
              }),
              data,
            }
          }),
        ),
      )
      .handle("vcs.base", () =>
        response(
          Effect.gen(function* () {
            const vcs = yield* Vcs.Service
            return yield* vcs
              .base()
              .pipe(Effect.mapError((error) => new ServiceUnavailableError({ service: "vcs", message: error.message })))
          }),
        ),
      )
      .handle("vcs.status", () =>
        response(
          Effect.gen(function* () {
            const vcs = yield* Vcs.Service
            return yield* vcs.status()
          }),
        ),
      )
      .handle("vcs.branch.list", (ctx) =>
        response(
          Effect.gen(function* () {
            const vcs = yield* Vcs.Service
            return yield* vcs.branches({ search: ctx.query.search, limit: Math.min(ctx.query.limit ?? 50, 100) })
          }),
        ),
      )
      .handle("vcs.diff", (ctx) =>
        response(
          Effect.gen(function* () {
            const vcs = yield* Vcs.Service
            return yield* vcs
              .diff(ctx.query.mode, {
                context: ctx.query.context,
                base: ctx.query.base,
                untracked: ctx.query.untracked,
              })
              .pipe(Effect.mapError((error) => new ServiceUnavailableError({ service: "vcs", message: error.message })))
          }),
        ),
      )
  }),
)
