export * as FileWrite from "./file-write.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import type { FileDiff } from "@opencode/schema/file-diff"
import { Bom } from "@opencode/util/bom"
import { Context, Effect, Layer } from "effect"
import { Environment } from "./environment/index.js"
import { FileAccess } from "./file-access.js"
import { FileMutation } from "./file-mutation.js"
import { Formatter } from "./formatter.js"
import { Permission } from "./permission.js"
import type { SessionErrors } from "./session/error.js"
import { fileDiff } from "./tool/plugin/file-diff.js"

export interface WriteInput {
  readonly path: string
  readonly content: string
}

export interface Written extends FileMutation.TextWriteResult {
  /** The file text after a formatter ran on it. */
  readonly formatted?: string
}

export interface Interface {
  /** Resolve a file to write and obtain external-directory approval. */
  readonly target: (
    file: string,
    context: FileAccess.Invocation,
    options?: Pick<FileAccess.ResolveInput, "links">,
  ) => Effect.Effect<FileAccess.Target, Environment.Failed | Permission.Error | SessionErrors.NotFoundError>
  /** Request edit approval for resolved targets, showing the changes when they are known. */
  readonly authorize: (
    target: FileAccess.Target | ReadonlyArray<FileAccess.Target>,
    context: FileAccess.Invocation,
    preview?:
      | FileDiff.Info
      | { readonly filepath: string; readonly diff: string; readonly files: ReadonlyArray<FileDiff.Info> },
  ) => Effect.Effect<void, Permission.Error | SessionErrors.NotFoundError>
  /** Write approved text, keeping an existing UTF-8 BOM, then format the file. */
  readonly commit: (
    target: FileAccess.Target,
    content: string,
  ) => Effect.Effect<Written, Environment.NotFound | Environment.WrongKind | Environment.Failed>
  /** Resolve, approve, write and format a whole file. */
  readonly write: (
    input: WriteInput,
    context: FileAccess.Invocation,
  ) => Effect.Effect<
    Written & { readonly diff: FileDiff.Info },
    Environment.NotFound | Environment.WrongKind | Environment.Failed | Permission.Error | SessionErrors.NotFoundError
  >
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileWrite") {}

export const authorize = Effect.fn("FileWrite.authorize")(function* (
  permission: Permission.Interface,
  target: FileAccess.Target | ReadonlyArray<FileAccess.Target>,
  context: FileAccess.Invocation,
  preview?: Parameters<Interface["authorize"]>[2],
) {
  const targets = "resource" in target ? [target] : target
  yield* FileAccess.authorizeLinked(permission, "edit", targets, context)
  yield* permission.assert(
    {
      action: "edit",
      resources: [...new Set(targets.map((target) => target.resource))],
      save: [...new Set(targets.map(FileAccess.always))],
      metadata:
        preview === undefined
          ? undefined
          : "files" in preview
            ? preview
            : // Shallow-copy so permission.evaluate hooks mutating the preview cannot alter a caller's diff.
              { files: [{ ...preview }] },
      ...Permission.invocation(context),
    },
    { aliases: FileAccess.aliases(targets) },
  )
})

export const format = Effect.fn("FileWrite.format")(function* (
  formatter: Formatter.Interface,
  target: FileAccess.Target,
  bom: boolean,
) {
  if (!(yield* formatter.file(target))) return undefined
  return yield* FileMutation.syncTextBom(target.environment.files, target.absolute, bom)
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const access = yield* FileAccess.Service
    const fileMutation = yield* FileMutation.Service
    const formatter = yield* Formatter.Service
    const permission = yield* Permission.Service

    const target = Effect.fn("FileWrite.target")(function* (
      file: string,
      context: FileAccess.Invocation,
      options?: Pick<FileAccess.ResolveInput, "links">,
    ) {
      const target = yield* access.resolve({ path: file, kind: "file", ...options })
      yield* access.authorizeExternal([target], context)
      return target
    })

    const serviceAuthorize: Interface["authorize"] = (target, context, preview) =>
      authorize(permission, target, context, preview)

    const commit = Effect.fn("FileWrite.commit")(function* (target: FileAccess.Target, content: string) {
      const written = yield* fileMutation.writeTextPreservingBom({ target, content })
      const formatted = yield* format(formatter, target, written.bom)
      if (formatted === undefined) return written
      return { ...written, formatted } satisfies Written
    })

    const write = Effect.fn("FileWrite.write")(function* (input: WriteInput, context: FileAccess.Invocation) {
      const resolved = yield* target(input.path, context)
      return yield* Effect.gen(function* () {
        const current = yield* FileMutation.readOptionalText(resolved.environment.files, resolved.absolute)
        const before = current?.text ?? ""
        const status = current ? "modified" : "added"
        const preview = fileDiff(resolved.resource, before, Bom.split(input.content).text, status)
        yield* serviceAuthorize(resolved, context, preview)
        const written: Written = yield* commit(resolved, input.content)
        const diff =
          written.formatted === undefined ? preview : fileDiff(written.resource, before, written.formatted, status)
        return { ...written, diff }
      }).pipe(fileMutation.withLock([resolved]))
    })

    return Service.of({ target, authorize: serviceAuthorize, commit, write })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [FileAccess.node, FileMutation.node, Formatter.node, Permission.node],
})
