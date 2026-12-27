export * as Config from "./config"

import { Global } from "@opencode/util/global"
import { Flock } from "@opencode/util/flock"
import { comparablePathKey } from "@opencode/util/path"
import { Context, Effect, FileSystem, Layer, Option, Schema } from "effect"
import { produce, type Draft } from "immer"
import { applyEdits, findNodeAtLocation, modify, parse, parseTree, type ParseError } from "jsonc-parser"
import path from "path"
import { ConfigMigration } from "./migrate"
import { Info, normalizeLegacyTabs, SchemaURL } from "./schema"

export * from "./schema"

export interface Interface {
  readonly path: string
  readonly get: () => Effect.Effect<Info>
  readonly update: (update: (draft: Draft<Info>) => void) => Effect.Effect<Info, Error>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/cli/config/Config") {}

const decode = Schema.decodeUnknownOption(Info)
const decodeRecord = Schema.decodeUnknownOption(Schema.Record(Schema.String, Schema.Unknown))
const empty: Info = {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem
    const global = yield* Global.Service
    const file = path.join(global.config, "cli.json")
    const resolveKey = (target: string) =>
      fs.realPath(target).pipe(
        Effect.orElseSucceed(() => path.resolve(target)),
        Effect.map(comparablePathKey),
      )
    const baseDirs = global.configDirs.slice(0, -1)
    const baseFiles =
      baseDirs.length === 0
        ? []
        : yield* Effect.gen(function* () {
            const primaryKey = yield* resolveKey(global.config)
            const entries = yield* Effect.forEach(baseDirs, (directory) =>
              resolveKey(directory).pipe(Effect.map((key) => ({ directory, key }))),
            )
            return entries
              .filter(
                (entry, index) =>
                  entry.key !== primaryKey && !entries.slice(index + 1).some((later) => later.key === entry.key),
              )
              .map((entry) => path.join(entry.directory, "cli.json"))
          })
    const content = process.env.OPENCODE_CLI_CONFIG_CONTENT
      ? Option.getOrUndefined(decode(parseRecord(process.env.OPENCODE_CLI_CONFIG_CONTENT)))
      : undefined

    let last = merge(content)
    const readFile = (target: string) =>
      fs.readFileString(target).pipe(Effect.catchReason("PlatformError", "NotFound", () => Effect.succeed(undefined)))
    const parseInfo = Effect.fnUntraced(function* (text: string | undefined) {
      if (text === undefined) return undefined
      const info = Option.getOrUndefined(decode(parseRecord(text)))
      if (!info) return yield* Effect.fail(new Error("Invalid CLI config"))
      return info
    })
    const read = readFile(file)
    const readBases = Effect.forEach(baseFiles, (target) =>
      readFile(target).pipe(
        Effect.flatMap(parseInfo),
        Effect.map((info) => (info ? resolveBasePlugins(info, path.dirname(target)) : undefined)),
      ),
    )

    const write = Effect.fnUntraced(function* (text: string) {
      const temp = file + ".tmp"
      yield* fs.makeDirectory(path.dirname(file), { recursive: true })
      yield* fs.writeFileString(temp, text, { mode: 0o600 })
      yield* fs.rename(temp, file)
    })

    const migrate = ConfigMigration.run({ file, config: global.config, state: global.state }).pipe(
      Effect.provideService(FileSystem.FileSystem, fs),
    )
    const withLock = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
      Effect.scoped(
        Effect.uninterruptibleMask((restore) =>
          Effect.gen(function* () {
            const lock = yield* restore(
              Effect.promise((signal) => Flock.acquire(file, { dir: path.join(global.state, "locks"), signal })),
            )
            yield* Effect.addFinalizer(() => Effect.promise(() => lock.release()))
            return yield* restore(effect)
          }),
        ),
      )
    const load = Effect.fnUntraced(function* (migration?: Info, bases?: readonly (Info | undefined)[]) {
      const layers = bases ?? (yield* readBases)
      if (migration) return merge(...layers, migration, content)
      const info = yield* read.pipe(Effect.flatMap(parseInfo))
      return merge(...layers, info, content)
    })

    const get = Effect.fn("cli.config.get")(() =>
      withLock(
        Effect.gen(function* () {
          const migration = yield* migrate.pipe(
            Effect.catchCause((cause) =>
              Effect.logWarning("failed to migrate cli config", { cause }).pipe(Effect.as(undefined)),
            ),
          )
          if (migration?.cause)
            yield* Effect.logWarning("failed to persist migrated cli config", { cause: migration.cause })
          last = yield* load(migration?.info).pipe(Effect.orElseSucceed(() => last))
          return last
        }),
      ),
    )

    const update = Effect.fn("cli.config.update")((update: (draft: Draft<Info>) => void) =>
      withLock(
        Effect.gen(function* () {
          const migration = yield* migrate
          if (migration?.cause) return yield* Effect.failCause(migration.cause)
          const bases = yield* readBases
          const current = yield* load(migration?.info, bases)
          last = current
          const next = produce(current, update)
          const edits = changes(current, next)
          if (!edits.length) return current
          const text = (yield* read) ?? JSON.stringify({ $schema: SchemaURL }, null, 2)
          const updated = edits.reduce((text, edit) => {
            if (edit.value === undefined) {
              const tree = parseTree(text)
              if (!tree || findNodeAtLocation(tree, edit.path) === undefined) return text
            }
            return applyEdits(
              text,
              modify(text, edit.path, edit.value, { formattingOptions: { tabSize: 2, insertSpaces: true } }),
            )
          }, text)
          if (updated === text) return current
          const errors: ParseError[] = []
          const config = Option.getOrUndefined(decode(parse(updated, errors, { allowTrailingComma: true })))
          if (errors.length || config === undefined) return yield* Effect.fail(new Error("Invalid CLI config update"))
          yield* write(updated.endsWith("\n") ? updated : updated + "\n")
          last = merge(...bases, config, content)
          return last
        }),
      ).pipe(Effect.mapError((cause) => new Error("Failed to update CLI config", { cause }))),
    )

    return Service.of({ path: file, get, update })
  }),
)

function resolveBasePlugins(info: Info, directory: string): Info {
  if (!info.plugins?.length) return info
  const resolveSpec = (spec: string) =>
    spec.startsWith("./") || spec.startsWith("../") ? path.resolve(directory, spec) : spec
  return {
    ...info,
    plugins: info.plugins.map((entry) =>
      typeof entry === "string" ? resolveSpec(entry) : { ...entry, package: resolveSpec(entry.package) },
    ),
  }
}

type Edit = { readonly path: (string | number)[]; readonly value: any }

function merge(...values: readonly (Info | undefined)[]) {
  return Option.getOrElse(
    decode(
      values.reduce<Record<string, unknown>>(
        (result, value) => mergeRecords(result, normalizeLegacyTabs(value) ?? {}),
        {},
      ),
    ),
    () => empty,
  )
}

function mergeRecords(base: object, overlay: object) {
  return Object.entries(overlay).reduce<Record<string, unknown>>(
    (result, [key, value]) => {
      result[key] = isRecord(result[key]) && isRecord(value) ? mergeRecords(result[key], value) : value
      return result
    },
    { ...base },
  )
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function parseRecord(text: string) {
  const errors: ParseError[] = []
  const value: unknown = parse(text, errors, { allowTrailingComma: true })
  if (errors.length) return undefined
  return Option.getOrUndefined(decodeRecord(value))
}

function changes(before: any, after: any, path: (string | number)[] = []): Edit[] {
  if (Object.is(before, after)) return []
  if (
    before !== null &&
    after !== null &&
    typeof before === "object" &&
    typeof after === "object" &&
    !Array.isArray(before) &&
    !Array.isArray(after)
  ) {
    return [...new Set([...Object.keys(before), ...Object.keys(after)])].flatMap((key) => {
      if (!(key in after)) return [{ path: [...path, key], value: undefined }]
      if (!(key in before)) return [{ path: [...path, key], value: after[key] }]
      return changes(before[key], after[key], [...path, key])
    })
  }
  return [{ path, value: after }]
}
