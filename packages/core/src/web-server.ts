export * as WebServer from "./web-server.js"

import { Shell } from "@opencode/schema/shell"
import { Context, Effect, Layer, Option, Schema } from "effect"
import path from "path"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Location } from "./location.js"
import { Project } from "./project.js"
import { Shell as ShellService } from "./shell.js"

const Package = Schema.Struct({
  scripts: Schema.optional(Schema.Record(Schema.String, Schema.String)),
})

const WebServerMetadata = Schema.Struct({
  webServer: Schema.Struct({
    directory: Schema.String,
    script: Schema.String,
  }),
})

export class Error extends Schema.TaggedError<Error>()("WebServer.Error", {
  message: Schema.String,
}) {}

export interface Detected {
  readonly directory: string
  readonly script: "dev" | "start" | "serve"
  readonly command: string
}

export interface Interface {
  readonly detect: () => Effect.Effect<Detected | undefined, Error>
  readonly list: () => Effect.Effect<Shell.Info[], Error>
  readonly start: (script: string) => Effect.Effect<Shell.Info, Error>
  readonly stop: (id: Shell.ID) => Effect.Effect<void, Error>
  readonly output: (id: Shell.ID, input?: Shell.OutputInput) => Effect.Effect<Shell.Output, Error>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/WebServer") {}

export const selectScript = (scripts: Readonly<Record<string, string>> | undefined): Detected["script"] | undefined =>
  scripts?.dev ? "dev" : scripts?.start ? "start" : scripts?.serve ? "serve" : undefined

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const project = yield* Project.Service
    const shell = yield* ShellService.Service
    const location = yield* Location.Service
    const fs = yield* FSUtil.Service

    const currentDirectory = Effect.fnUntraced(function* () {
      const directory = yield* fs.resolve(location.directory)
      const projects = yield* project.list()
      const key = process.platform === "win32" ? directory.toLowerCase() : directory
      const known = projects.some((item) =>
        [item.canonical, ...item.sandboxes].some((candidate) => {
          const value = path.resolve(candidate)
          return (process.platform === "win32" ? value.toLowerCase() : value) === key
        }),
      )
      if (!known) return yield* new Error({ message: "Choose a directory from a known project or worktree." })
      return directory
    })

    const detect = Effect.fn("WebServer.detect")(function* () {
      const directory = yield* currentDirectory()
      const text = yield* fs
        .readFileStringSafe(path.join(directory, "package.json"))
        .pipe(Effect.mapError((cause) => new Error({ message: String(cause) })))
      if (!text) return undefined
      const json = Option.getOrUndefined(Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))(text))
      if (json === undefined) return undefined
      const pkg = Option.getOrUndefined(Schema.decodeUnknownOption(Package)(json))
      const script = selectScript(pkg?.scripts)
      if (!script) return undefined
      return { directory, script, command: `bun run ${script}` }
    })

    const getOwned = Effect.fnUntraced(function* (id: Shell.ID) {
      const directory = yield* currentDirectory()
      const info = yield* shell
        .get(id)
        .pipe(
          Effect.catchTag("Shell.NotFoundError", () =>
            Effect.fail(new Error({ message: "The project server is no longer available." })),
          ),
        )
      const metadata = Option.getOrUndefined(Schema.decodeUnknownOption(WebServerMetadata)(info.metadata))
      if (metadata?.webServer.directory !== directory)
        return yield* new Error({ message: "This process is not a server for the selected project." })
      return info
    })

    return Service.of({
      detect,
      list: Effect.fn("WebServer.list")(function* () {
        const directory = yield* currentDirectory()
        return (yield* shell.list()).filter((info) => {
          const metadata = Option.getOrUndefined(Schema.decodeUnknownOption(WebServerMetadata)(info.metadata))
          return metadata?.webServer.directory === directory
        })
      }),
      start: Effect.fn("WebServer.start")(function* (requested) {
        const detected = yield* detect()
        if (!detected || detected.script !== requested)
          return yield* new Error({ message: "No supported web server script was found for this project." })
        return yield* shell
          .create({
            command: detected.command,
            cwd: detected.directory,
            timeout: 0,
            metadata: { webServer: { directory: detected.directory, script: detected.script } },
          })
          .pipe(Effect.mapError((cause) => new Error({ message: String(cause) })))
      }),
      stop: Effect.fn("WebServer.stop")(function* (id) {
        yield* getOwned(id)
        yield* shell
          .stop(id, "killed")
          .pipe(
            Effect.catchTag("Shell.NotFoundError", () =>
              Effect.fail(new Error({ message: "The project server is no longer available." })),
            ),
          )
      }),
      output: Effect.fn("WebServer.output")(function* (id, input) {
        yield* getOwned(id)
        return yield* shell
          .output(id, input)
          .pipe(
            Effect.catchTag("Shell.NotFoundError", () =>
              Effect.fail(new Error({ message: "The project server is no longer available." })),
            ),
          )
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [FSUtil.node, Project.node, ShellService.node, Location.node],
})
