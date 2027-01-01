import { FileAccess } from "@opencode/core/file-access"
import { Job } from "@opencode/core/job"
import { Shell } from "@opencode/core/shell"
import { Location } from "@opencode/core/location"
import { Effect } from "effect"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { ServiceUnavailableError, ShellNotFoundError } from "@opencode/protocol/errors"
import { Api } from "../api"
import { response } from "../location"

export const ShellHandler = HttpApiBuilder.group(Api, "server.shell", (handlers) =>
  Effect.gen(function* () {
    const jobs = yield* Job.Service
    return handlers
      .handle(
        "shell.list",
        Effect.fnUntraced(function* () {
          const shell = yield* Shell.Service
          return yield* response(shell.list())
        }),
      )
      .handle(
        "shell.create",
        Effect.fnUntraced(function* (ctx) {
          const shell = yield* Shell.Service
          const location = yield* Location.Service
          const access = yield* FileAccess.Service
          const cwd = ctx.payload.cwd || location.directory
          return yield* response(
            access.resolve({ path: cwd, kind: "directory" }).pipe(
              Effect.flatMap((target) =>
                shell.create({ ...ctx.payload, cwd: target.absolute, environment: target.environment }),
              ),
              Effect.mapError((error) => new ServiceUnavailableError({ message: error.message, service: "shell" })),
            ),
          )
        }),
      )
      .handle(
        "shell.get",
        Effect.fnUntraced(function* (ctx) {
          const shell = yield* Shell.Service
          return yield* response(
            shell
              .get(ctx.params.id)
              .pipe(
                Effect.catchTag(
                  "Shell.NotFoundError",
                  () =>
                    new ShellNotFoundError({ id: ctx.params.id, message: `Shell command not found: ${ctx.params.id}` }),
                ),
              ),
          )
        }),
      )
      .handle(
        "shell.output",
        Effect.fnUntraced(function* (ctx) {
          const shell = yield* Shell.Service
          return yield* response(
            shell
              .output(ctx.params.id, { cursor: ctx.query.cursor, limit: ctx.query.limit })
              .pipe(
                Effect.catchTag(
                  "Shell.NotFoundError",
                  () =>
                    new ShellNotFoundError({ id: ctx.params.id, message: `Shell command not found: ${ctx.params.id}` }),
                ),
              ),
          )
        }),
      )
      .handle(
        "shell.remove",
        Effect.fnUntraced(function* (ctx) {
          const shell = yield* Shell.Service
          // A shell tool's command has a job under the same ID. Cancel it first, so the session hears of a cancel
          // rather than a failure to find the removed shell. Code Mode can't call this route, so a user did.
          yield* shell.get(ctx.params.id).pipe(
            Effect.andThen(jobs.cancel(ctx.params.id, { byUser: true })),
            Effect.andThen(shell.remove(ctx.params.id)),
            Effect.catchTag("Shell.NotFoundError", () => Effect.void),
          )
          return HttpApiSchema.NoContent.make()
        }),
      )
  }),
)
