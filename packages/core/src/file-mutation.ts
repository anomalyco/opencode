export * as FileMutation from "./file-mutation.js"

import { isUtf8 } from "node:buffer"
import { randomUUID } from "node:crypto"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Exit, Layer, Schema, Stream } from "effect"
import { KeyedMutex } from "./effect/keyed-mutex.js"
import { FSUtil } from "@opencode/util/fs-util"
import { Bom } from "@opencode/util/bom"
import { Environment } from "./environment/index.js"
import type { Files } from "./environment/index.js"
import { FileAccess } from "./file-access.js"
import { AbsolutePath } from "./schema.js"

export type Target = Pick<FileAccess.Target, "absolute" | "resource" | "environment">

const POWERSHELL_SCRIPT = /\.ps(1|m1|d1)$/i
const NON_ASCII = /[^\x00-\x7f]/

/**
 * Whether a new file needs a UTF-8 BOM: Windows PowerShell 5.1 reads a script without one in the ANSI code page, so
 * non-ASCII text in a new .ps1, .psm1 or .psd1 file would break there. PowerShell 7 accepts the BOM.
 */
export function newFileBom(absolute: string, text: string) {
  return POWERSHELL_SCRIPT.test(absolute) && NON_ASCII.test(text)
}

export interface WriteInput {
  readonly target: Target
  readonly content: string | Uint8Array
}

export interface WriteStreamInput<E = never> {
  readonly target: Target
  readonly content: Stream.Stream<Uint8Array, E>
}

export interface TextWriteInput {
  readonly target: Target
  readonly content: string
}

export interface WriteResult {
  readonly operation: "write"
  readonly target: string
  readonly resource: string
  readonly existed: boolean
}

export interface WriteStreamResult extends WriteResult {
  readonly bytesWritten: number
}

export interface TextWriteResult extends WriteResult {
  readonly bom: boolean
}

export interface Interface {
  /**
   * Serialize a complete read/prepare/write mutation transaction by file. A typed path is located first, so it
   * names its machine when the text does.
   */
  readonly withLock: (
    targets: ReadonlyArray<Environment.Place | string>,
  ) => <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E | Environment.Failed, R>
  readonly write: (input: WriteInput) => Effect.Effect<WriteResult, Environment.Failed>
  /** Stream bytes into a file, creating missing parent directories and staging through a temp file. */
  readonly writeStream: <E>(input: WriteStreamInput<E>) => Effect.Effect<WriteStreamResult, E | Environment.Failed>
  /** Add bytes to the end of a file, creating it when missing. */
  readonly append: (input: WriteInput) => Effect.Effect<WriteResult, Environment.Failed>
  /** Stream bytes onto the end of a file under one lock and stat, creating it and missing parents when absent. */
  readonly appendStream: <E>(input: WriteStreamInput<E>) => Effect.Effect<WriteStreamResult, E | Environment.Failed>
  /** Write text while retaining an existing UTF-8 BOM and emitting at most one BOM. */
  readonly writeTextPreservingBom: (
    input: TextWriteInput,
  ) => Effect.Effect<TextWriteResult, Environment.WrongKind | Environment.Failed>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileMutation") {}

export class InvalidUtf8Error extends Schema.TaggedError<InvalidUtf8Error>()("FileMutation.InvalidUtf8Error", {
  path: Schema.String,
}) {
  override get message() {
    return "file is not valid UTF-8. It was left unchanged because rewriting it as text would replace every byte that is not UTF-8 with U+FFFD; change it with a tool that preserves its bytes, or convert it to UTF-8 first"
  }
}

export const readText = Effect.fn("FileMutation.readText")(function* (files: Files, target: string) {
  return Bom.decodeBytes((yield* files.read(target)).bytes)
})

/** Read text that will be rewritten. Decoding replaces invalid bytes with U+FFFD, so such files are refused. */
export const readEditableText = Effect.fn("FileMutation.readEditableText")(function* (files: Files, target: string) {
  const bytes = (yield* files.read(target)).bytes
  if (!isUtf8(bytes)) return yield* new InvalidUtf8Error({ path: target })
  return Bom.decodeBytes(bytes)
})

export const readOptionalText = Effect.fn("FileMutation.readOptionalText")(function* (files: Files, target: string) {
  const result = yield* files.read(target).pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))
  return result ? Bom.decodeBytes(result.bytes) : undefined
})

export const syncTextBom = Effect.fn("FileMutation.syncTextBom")(function* (
  files: Files,
  target: string,
  bom: boolean,
) {
  const synced = Bom.syncBytes((yield* files.read(target)).bytes, bom)
  if (synced.bytes) yield* files.write(target, synced.bytes)
  return synced.text
})

/** Share transaction locks across Location graphs within the same host. */
class TransactionLocks extends Context.Service<TransactionLocks, KeyedMutex.KeyedMutex<string>>()(
  "@opencode/FileMutation.TransactionLocks",
) {}

const transactionLocksNode = makeGlobalNode({
  service: TransactionLocks,
  layer: Layer.effect(TransactionLocks, KeyedMutex.make<string>()),
  deps: [],
})

const lockKey = (target: Environment.Place) =>
  FileAccess.key({
    absolute: AbsolutePath.make(FSUtil.resolve(target.absolute)),
    environment: target.environment,
  })

/**
 * Mutation locking is host-local and serializes cooperating OpenCode
 * changes; external writes can still race.
 */
const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const access = yield* FileAccess.Service
    const transactionLocks = yield* TransactionLocks
    // File tools call write operations inside withLock. Keep operation locks separate so those nested calls cannot
    // deadlock. Only transaction locks resolve paths: resolving here would split locks at dangling symlinks and throw
    // before the filesystem can return a typed error for cyclic ones.
    const operationLocks = KeyedMutex.makeUnsafe<string>()
    const withLock: Interface["withLock"] = (targets) => (effect) =>
      Effect.gen(function* () {
        const places = yield* Effect.forEach(targets, (target) =>
          typeof target === "string" ? access.locate(target) : Effect.succeed(target),
        )
        return yield* [...new Set(places.map(lockKey))]
          .sort()
          .reduceRight((result, file) => transactionLocks.withLock(file)(result), effect)
      })
    const withTargetLock =
      (target: Target) =>
      <A, E, R>(effect: Effect.Effect<A, E, R>) =>
        operationLocks.withLock(FileAccess.key(target))(Effect.uninterruptible(effect))

    const writeResult = (target: Target, existed: boolean): WriteResult => ({
      operation: "write",
      target: target.absolute,
      resource: target.resource,
      existed,
    })

    const put = (input: WriteInput, store: "write" | "append") =>
      withTargetLock(input.target)(
        Effect.gen(function* () {
          const existed = yield* input.target.environment.files.stat(input.target.absolute).pipe(
            Effect.as(true),
            Effect.catchTag("Environment.NotFound", () => Effect.succeed(false)),
          )
          yield* input.target.environment.files[store](
            input.target.absolute,
            typeof input.content === "string" ? new TextEncoder().encode(input.content) : input.content,
          )
          return writeResult(input.target, existed)
        }),
      )

    const write = Effect.fn("FileMutation.write")((input: WriteInput) => put(input, "write"))

    const putStream = <E>(input: WriteStreamInput<E>, mode: "write" | "append") =>
      operationLocks.withLock(FileAccess.key(input.target))(
        Effect.gen(function* () {
          const files = input.target.environment.files
          const absolute = input.target.absolute
          const dir = input.target.environment.path.dirname(absolute)
          const existing = yield* files
            .stat(absolute)
            .pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))
          if (existing?.type === "directory")
            return yield* new Environment.Failed({
              path: absolute,
              cause: new Environment.WrongKind({ path: absolute, actual: existing.type }),
            })
          const existed = existing !== undefined
          if (!existed) yield* files.mkdir(dir)
          if (mode === "append") {
            const bytesWritten = yield* Stream.runFoldEffect(input.content, () => 0, (total, chunk) =>
              chunk.byteLength === 0
                ? Effect.succeed(total)
                : Effect.as(files.append(absolute, chunk), total + chunk.byteLength),
            )
            if (!existed && bytesWritten === 0) yield* files.append(absolute, new Uint8Array(0))
            return { ...writeResult(input.target, existed), bytesWritten }
          }
          if (files.writeStream) {
            let bytesWritten = 0
            const counted = Stream.map(input.content, (chunk) => {
              bytesWritten += chunk.byteLength
              return chunk
            })
            yield* files.writeStream(absolute, counted)
            return { ...writeResult(input.target, existed), bytesWritten }
          }
          // Stage in a sibling temp file so a failed or interrupted stream never leaves a partial target.
          const temporary = input.target.environment.path.join(dir, `.opencode-copy-${randomUUID()}.tmp`)
          const bytesWritten = yield* Effect.gen(function* () {
            const total = yield* Stream.runFoldEffect(input.content, () => 0, (acc, chunk) =>
              chunk.byteLength === 0
                ? Effect.succeed(acc)
                : Effect.as(
                    acc === 0 ? files.write(temporary, chunk) : files.append(temporary, chunk),
                    acc + chunk.byteLength,
                  ),
            )
            if (total === 0) yield* files.write(temporary, new Uint8Array(0))
            yield* Effect.uninterruptible(
              files.move(temporary, absolute).pipe(
                Effect.catchTag("Environment.NotFound", (cause) =>
                  Effect.fail(new Environment.Failed({ path: absolute, cause })),
                ),
              ),
            )
            return total
          }).pipe(
            Effect.onExit((exit) => (Exit.isSuccess(exit) ? Effect.void : files.remove(temporary).pipe(Effect.ignore))),
          )
          return { ...writeResult(input.target, existed), bytesWritten }
        }),
      )

    const writeStream = Effect.fn("FileMutation.writeStream")(<E>(input: WriteStreamInput<E>) =>
      putStream(input, "write"),
    )

    const append = Effect.fn("FileMutation.append")((input: WriteInput) => put(input, "append"))

    const appendStream = Effect.fn("FileMutation.appendStream")(<E>(input: WriteStreamInput<E>) =>
      putStream(input, "append"),
    )

    const writeTextPreservingBom = Effect.fn("FileMutation.writeTextPreservingBom")((input: TextWriteInput) =>
      withTargetLock(input.target)(
        Effect.gen(function* () {
          const next = Bom.split(input.content)
          const current = yield* input.target.environment.files
            .read(input.target.absolute, { offset: 0, length: 3 })
            .pipe(
              Effect.map((result) => result.bytes),
              Effect.catchTag("Environment.NotFound", () => Effect.undefined),
            )
          // An existing file keeps what it has; a new one may need a BOM (see newFileBom).
          const bom =
            Boolean(current && Bom.has(current)) ||
            next.bom ||
            (current === undefined && newFileBom(input.target.absolute, next.text))
          yield* input.target.environment.files.write(
            input.target.absolute,
            new TextEncoder().encode(Bom.join(next.text, bom)),
          )
          return { ...writeResult(input.target, current !== undefined), bom }
        }),
      ),
    )

    return Service.of({ withLock, write, writeStream, append, appendStream, writeTextPreservingBom })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [FileAccess.node, transactionLocksNode] })

/**
 * Deferred until the corresponding integrations exist.
 */
// TODO: Publish watcher/file-edit events after watcher integration exists.
// TODO: Add snapshots / undo after snapshot design exists.
// TODO: Notify LSP and collect diagnostics after LSP runtime exists.
// TODO: Design multi-file transactions / rollback if patch needs atomic edits.
// Until then, edits are sequential and report partial application.
// TODO: Define crash recovery and idempotency for side effects between Tool.Called and durable settlement.
