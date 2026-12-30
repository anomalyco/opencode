export * as ProjectImport from "./project-import.js"

import { existsSync, mkdirSync, mkdtempSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs"
import path from "node:path"
import { Unzip, UnzipInflate, UnzipPassThrough } from "fflate"
import { Context, Effect, Layer, Schema } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Git } from "./git.js"
import { Project } from "./project.js"
import { AbsolutePath } from "./schema.js"
import { EnvironmentHost } from "./environment/host.js"

const MAX_ZIP_BYTES = 50 * 1024 * 1024
const MAX_ZIP_FILES = 10_000
const MAX_ZIP_FILE_BYTES = 100 * 1024 * 1024
const MAX_ZIP_TOTAL_BYTES = 512 * 1024 * 1024

export class Error extends Schema.TaggedError<Error>()("ProjectImport.Error", {
  message: Schema.String,
}) {}

export interface Interface {
  readonly clone: (remote: string, directory: string) => Effect.Effect<{ readonly directory: string }, Error>
  readonly unzip: (archive: Uint8Array, directory: string) => Effect.Effect<{ readonly directory: string }, Error>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ProjectImport") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const host = yield* EnvironmentHost.Service
    const git = yield* Git.Service
    const project = yield* Project.Service
    const fs = yield* FSUtil.Service

    const destination = Effect.fnUntraced(function* (input: string) {
      if (!host.available) return yield* new Error({ message: "Project imports require a local server." })
      if (!path.isAbsolute(input) || input !== input.trim())
        return yield* new Error({ message: "Choose an absolute destination directory." })
      const directory = path.resolve(input)
      if (yield* fs.existsSafe(directory))
        return yield* new Error({ message: "The destination already exists. Choose a new directory." })
      yield* fs
        .ensureDir(path.dirname(directory))
        .pipe(Effect.mapError((cause) => new Error({ message: String(cause) })))
      return directory
    })

    return Service.of({
      clone: Effect.fn("ProjectImport.clone")(function* (remote, requestedDirectory) {
        const normalizedRemote = githubRemote(remote)
        if (!normalizedRemote) return yield* new Error({ message: "Enter a valid GitHub repository URL." })
        const directory = yield* destination(requestedDirectory)
        const repository = yield* git.repo
          .clone({ remote: normalizedRemote, directory: AbsolutePath.make(directory) })
          .pipe(Effect.mapError((cause) => new Error({ message: cause.message })))
        const resolved = yield* project
          .resolve(repository.worktree)
          .pipe(Effect.mapError((cause) => new Error({ message: String(cause) })))
        return { directory: resolved.directory }
      }),
      unzip: Effect.fn("ProjectImport.unzip")(function* (archive, requestedDirectory) {
        if (!archive.byteLength || archive.byteLength > MAX_ZIP_BYTES)
          return yield* new Error({ message: "ZIP files must be no larger than 50 MiB." })
        const directory = yield* destination(requestedDirectory)
        const projectDirectory = yield* Effect.try({
          try: () => {
            const staging = mkdtempSync(path.join(path.dirname(directory), ".opencode-project-import-"))
            try {
              extractZip(archive, staging)
              const entries = existsSync(path.join(staging, "package.json"))
                ? []
                : readdirSync(staging, { withFileTypes: true })
              const only = entries.length === 1 && entries[0]?.isDirectory() ? entries[0].name : undefined
              const nested =
                only && existsSync(path.join(staging, only, "package.json")) ? path.join(staging, only) : staging
              if (existsSync(directory))
                throw new globalThis.Error("The destination appeared while importing. Choose a new directory.")
              renameSync(staging, directory)
              return nested === staging ? directory : path.join(directory, path.relative(staging, nested))
            } catch (cause) {
              rmSync(staging, { recursive: true, force: true })
              throw cause
            }
          },
          catch: (cause) => new Error({ message: cause instanceof globalThis.Error ? cause.message : String(cause) }),
        })
        const resolved = yield* project
          .resolve(AbsolutePath.make(projectDirectory))
          .pipe(Effect.mapError((cause) => new Error({ message: String(cause) })))
        return { directory: resolved.directory }
      }),
    })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [EnvironmentHost.node, Git.node, Project.node, FSUtil.node],
})

export function githubRemote(remote: string) {
  const match = /^(?:https:\/\/github\.com\/|git@github\.com:)?([\w.-]+\/[\w.-]+?)(?:\.git)?\/?$/i.exec(remote.trim())
  if (!match) return
  const [owner, repo] = match[1]!.split("/")
  if (!owner || !repo || owner === "." || owner === ".." || repo === "." || repo === "..") return
  return `https://github.com/${owner}/${repo}.git`
}

function extractZip(archive: Uint8Array, directory: string) {
  let failure: string | undefined
  let total = 0
  let count = 0
  const written = new Set<string>()
  const unzip = new Unzip((file) => {
    count++
    if (count > MAX_ZIP_FILES) {
      failure = "The ZIP contains too many entries."
      return
    }

    const relative = safeZipPath(file.name)
    if (!relative) {
      failure = "The ZIP contains an unsafe file path."
      return
    }

    const target = path.resolve(directory, relative)
    if (!target.startsWith(`${directory}${path.sep}`)) {
      failure = "The ZIP contains an unsafe file path."
      return
    }

    if (file.name.endsWith("/")) {
      mkdirSync(target, { recursive: true })
      file.ondata = (error, chunk) => {
        if (error) {
          failure = error.message
          return
        }
        if (chunk.length > 0) {
          failure = "The ZIP contains data for a directory entry."
          file.terminate()
        }
      }
      file.start()
      return
    }

    if (written.has(relative)) {
      failure = "The ZIP contains duplicate file paths."
      return
    }
    written.add(relative)
    if (file.originalSize !== undefined && file.originalSize > MAX_ZIP_FILE_BYTES) {
      failure = "A ZIP file is larger than 100 MiB."
      return
    }

    mkdirSync(path.dirname(target), { recursive: true })
    const chunks: Uint8Array[] = []
    let size = 0
    file.ondata = (error, chunk, final) => {
      if (error) {
        failure = error.message
        return
      }
      size += chunk.length
      total += chunk.length
      if (size > MAX_ZIP_FILE_BYTES) failure = "A ZIP file is larger than 100 MiB."
      if (total > MAX_ZIP_TOTAL_BYTES) failure = "The ZIP expands beyond 512 MiB."
      if (failure) {
        file.terminate()
        return
      }
      chunks.push(chunk)
      if (!final) return
      const content = new Uint8Array(size)
      let offset = 0
      for (const part of chunks) {
        content.set(part, offset)
        offset += part.length
      }
      writeFileSync(target, content, { flag: "wx", mode: 0o644 })
    }
    file.start()
  })
  unzip.register(UnzipInflate)
  unzip.register(UnzipPassThrough)
  unzip.push(archive, true)
  if (failure) throw new globalThis.Error(failure)
}

export function safeZipPath(name: string) {
  if (!name || name.startsWith("/") || name.includes("\\") || /^[a-z]:/i.test(name) || /[\u0000-\u001f]/.test(name))
    return
  const parts = name.split("/")
  if (parts.at(-1) === "") parts.pop()
  if (parts.length === 0 || parts.some((part) => !part || part === "." || part === "..")) return
  if (
    process.platform === "win32" &&
    parts.some(
      (part) =>
        /[<>:"|?*]/.test(part) || /[. ]$/.test(part) || /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i.test(part),
    )
  )
    return
  return parts.join(path.sep)
}
