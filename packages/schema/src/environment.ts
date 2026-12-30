export * as Environment from "./environment.js"

import { Schema } from "effect"
import { AbsolutePath } from "./schema.js"

// An environment's name: what a path will later use to say where it lives.
export const ID = Schema.String.pipe(Schema.brand("Environment.ID"))
export type ID = typeof ID.Type

/**
 * The server's own Location/environment name. Unlike core's `Environment.local` flag, this still matches on runtimes
 * without a local host OS (such as workerd) so bare server Locations remain distinct from sandboxed workspace Locations.
 */
export const localID = ID.make("local")

/** Where a file or a directory is: an absolute path in an environment. */
export const Place = Schema.Struct({
  absolute: AbsolutePath,
  environment: Schema.Struct({ id: ID }),
})
export type Place = typeof Place.Type

export const FileType = Schema.Literals(["file", "directory", "symlink", "other"])
export type FileType = typeof FileType.Type

export interface FileInfo {
  readonly type: FileType
  readonly size: number
  readonly mtimeMs: number
}

export interface DirEntry {
  readonly name: string
  readonly type: FileType
}

export class NotFound extends Schema.TaggedError<NotFound>()("Environment.NotFound", {
  path: Schema.String,
}) {}

export class WrongKind extends Schema.TaggedError<WrongKind>()("Environment.WrongKind", {
  path: Schema.String,
  actual: FileType,
}) {}

export class Failed extends Schema.TaggedError<Failed>()("Environment.Failed", {
  path: Schema.String,
  cause: Schema.Defect(),
  /** True when the failure came from a temporary link or transport drop rather than the target path itself. */
  transient: Schema.optionalKey(Schema.Boolean),
}) {
  override get message() {
    if (this.cause instanceof Error) return this.cause.message
    return this.cause === undefined || this.cause === null ? "" : String(this.cause)
  }
}

export type FileError = NotFound | WrongKind | Failed

export type Availability =
  | { readonly _tag: "Ready" }
  /** Not running now, and woken by its first operation. */
  | { readonly _tag: "Cold" }
  /** Cannot take work, as `error` says: a machine whose worker is offline, or one that does not exist. */
  | { readonly _tag: "Unavailable"; readonly error: Error }
