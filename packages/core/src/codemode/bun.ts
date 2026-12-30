export * as CodeModeBun from "./bun.js"

import { Extension, Host } from "@opencode/codemode"
import { FSUtil } from "@opencode/util/fs-util"
import { Glob } from "@opencode/util/glob"
import { isUtf8 } from "buffer"
import { Context, Effect, Option } from "effect"
import { constants } from "os"
import path from "path"
import { fileURLToPath } from "url"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import { FileAccess } from "../file-access.js"
import { FileMutation } from "../file-mutation.js"
import { FileWrite } from "../file-write.js"
import { Location } from "../location.js"
import { Permission } from "../permission.js"
import { AbsolutePath } from "../schema.js"
import { fileDiff } from "../tool/plugin/file-diff.js"
import { CodeModeDiffs } from "./diffs.js"
import { CodeModeExecution, later } from "./execution.js"

/** The session's file services, which the `Bun` global reads and writes through. */
export type Services = FileAccess.Service | FileWrite.Service | FileMutation.Service

/** Maximum bytes an in-memory Code Mode file read may return (50 MiB). */
export const MAX_READ_BYTES = 50 * 1024 * 1024

type Host = {
  readonly context: FileAccess.Invocation
  readonly access: FileAccess.Interface
  readonly fileWrite: FileWrite.Interface
  readonly fileMutation: FileMutation.Interface
  readonly permission: Permission.Interface
}
type Range = { readonly offset: number; readonly length: number }

// What a BunFile names: the path as the program wrote it, where it resolved to when `Bun.file` asked to read it, and
// the part of the file a slice covers.
type Handle = { readonly name: string; readonly target: FileAccess.Target; readonly range?: Range }

// A BunFile reaches a program as a copy and comes back as another, but its functions come back as themselves: its
// `bytes` function says which file a value passed to `Bun.write` or `fetch` is, and its type.
const handles = new WeakMap<Function, Handle & { readonly type: string }>()

// A run gets `Bun` only in full Code Mode, which also gives it the session's file services (see `CodeModeTool.create`).
const service = <I, S>(key: Context.Key<I, S>) =>
  Effect.flatMap(Effect.serviceOption(key), (found) =>
    Option.isSome(found)
      ? Effect.succeed(found.value)
      : Effect.die(new Error("Code Mode Bun needs the session's file services.")),
  )

// One file operation, acting for the execute call as a tool does. A permission error reaches the program as core
// reports it; any other failure carries Node's `code`, `syscall` and `path`, so `e.code === "ENOENT"` works.
const call = <A, E>(syscall: string, name: string, body: (host: Host) => Effect.Effect<A, E>) =>
  Effect.gen(function* () {
    return yield* body({
      context: yield* CodeModeExecution.Service,
      access: yield* service(FileAccess.Service),
      fileWrite: yield* service(FileWrite.Service),
      fileMutation: yield* service(FileMutation.Service),
      permission: yield* Permission.Service,
    })
  }).pipe(Effect.mapError((error) => nodeError(error, syscall, name)))

// `Bun.file` asks read permission, and external-directory approval outside the project, once: the file's own reads
// don't ask again, and its writes ask only edit. Bun reads `size` and `lastModified` when a program asks for them. A
// program's copy of the file can't ask later, so they are read here. A missing file has Bun's values for one.
const open = (input: string | URL, options?: { readonly type?: string }) => {
  supports("Bun.file", options, ["type"])
  const name = toPath(input)
  return call("stat", name, (host) =>
    Effect.gen(function* () {
      const target = yield* host.access.authorizeRead(name, host.context)
      const info = yield* followed(target.environment.files, target.absolute).pipe(
        Effect.catchTag("Environment.NotFound", () => Effect.undefined),
      )
      return file(
        { name, target },
        options?.type ?? mime(name),
        info?.size ?? 0,
        Math.trunc(info?.mtimeMs ?? 2 ** 52 - 1),
      )
    }),
  )
}

// The part of Bun's BunFile that is implemented.
const file = (handle: Handle, type: string, size: number, lastModified: number) => {
  const bytes = later(() => read(handle))
  handles.set(bytes, { ...handle, type })
  const unlink = later(() => remove(handle))
  // As Blob.slice: a negative index counts from the end, and a string in any position is the new type.
  const index = (value: number | string | undefined, fallback: number) => {
    if (typeof value !== "number") return fallback
    return value < 0 ? Math.max(size + value, 0) : Math.min(value, size)
  }
  return {
    name: handle.name,
    type,
    size,
    lastModified,
    text: later(() => read(handle).pipe(Effect.map(decode))),
    // The program catches the SyntaxError JSON.parse throws, as it would from Bun.
    json: later(() =>
      read(handle).pipe(
        Effect.flatMap((bytes) =>
          Effect.try({ try: (): unknown => JSON.parse(decode(bytes)), catch: (error) => error }),
        ),
      ),
    ),
    bytes,
    arrayBuffer: later(() => read(handle).pipe(Effect.map(arrayBuffer))),
    exists: later(() => exists(handle)),
    stat: later(() => stat(handle)),
    slice: (...args: ReadonlyArray<number | string | undefined>): unknown => {
      const start = index(args[0], 0)
      const length = Math.max(index(args[1], size) - start, 0)
      return file(
        { ...handle, range: { offset: (handle.range?.offset ?? 0) + start, length } },
        args.find((item) => typeof item === "string") ?? type,
        length,
        lastModified,
      )
    },
    write: later((data: unknown) => write(handle, data)),
    delete: unlink,
    unlink,
    writer: (options?: { readonly highWaterMark?: number }) => writer(handle, options),
  }
}

export const readTooLarge = (name: string, size?: number) => {
  const what = size === undefined ? `more than 50 MiB from "${name}"` : `${size} bytes from "${name}"`
  return new RangeError(
    `Cannot read ${what} into memory (limit is 50 MiB). Use file(path).slice(startByte, endByte) to read a smaller range, or stream it with file(dest).write(file(src)).`,
  )
}

export const readWhole = (files: Environment.Files, absolute: string, name: string, size: number) =>
  Effect.gen(function* () {
    if (size > MAX_READ_BYTES) return yield* Effect.fail(readTooLarge(name, size))
    // Cap the read itself so 0-byte pseudo-files and files growing after stat cannot exceed the limit.
    const bytes = (yield* files.read(absolute, { offset: 0, length: MAX_READ_BYTES + 1 })).bytes
    if (bytes.byteLength > MAX_READ_BYTES) return yield* Effect.fail(readTooLarge(name))
    // A plain Uint8Array over the same memory: a driver may give a Buffer.
    return new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  })

const MAX_LINK_HOPS = 40

const statOption = (files: Environment.Files, absolute: string) =>
  files.stat(absolute).pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))

/**
 * The file a destination symlink leads to, with its external directory approved, or the target itself. Writes follow
 * links, even to a file that does not exist yet, so edit approval has to cover this file too, and writeStream's atomic
 * rename has to land on it instead of replacing the link.
 */
export const linkDestination = (
  host: {
    readonly context: FileAccess.Invocation
    readonly access: FileAccess.Interface
  },
  target: FileAccess.Target,
) =>
  Effect.gen(function* () {
    const files = target.environment.files
    const realpath = files.realpath
    if (!realpath) return target
    const info = yield* statOption(files, target.absolute)
    if (info?.type !== "symlink") return target
    const resolved = yield* realpath(target.absolute).pipe(
      Effect.catchTag("Environment.NotFound", () => danglingDestination(target.environment, target.absolute)),
    )
    const lexical = yield* mapToWorkingDirectory(target.environment, resolved)
    const destination = yield* host.access.resolve({ path: lexical, kind: "file", base: target })
    const result = lexical === resolved ? destination : { ...destination, absolute: AbsolutePath.make(resolved) }
    if (result.externalDirectory?.resource !== target.externalDirectory?.resource)
      yield* host.access.authorizeExternal([result], host.context)
    return result
  })

// A realpath target under the working directory's real path must keep the lexical working directory prefix so
// FileAccess.resolve computes the expected internal flag and relative permission resource.
const mapToWorkingDirectory = (
  environment: Environment.Interface,
  resolved: string,
): Effect.Effect<string, Environment.NotFound | Environment.Failed> =>
  Effect.gen(function* () {
    const files = environment.files
    if (!files.realpath) return resolved
    // Environment.Service is optional in CodeModeTool.services; only remap when a session working directory is known.
    const current = yield* Environment.CurrentWorkingDirectory
    const workingDirectory =
      current ??
      Option.all({
        location: yield* Effect.serviceOption(Location.Service),
        environment: yield* Effect.serviceOption(Environment.Service),
      }).pipe(
        Option.map((found) => ({ absolute: found.location.directory, environment: found.environment })),
        Option.getOrUndefined,
      )
    if (!workingDirectory || workingDirectory.environment.id !== environment.id) return resolved
    const rules = environment.path
    const canonical = yield* files
      .realpath(workingDirectory.absolute)
      .pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))
    if (canonical === undefined || !FSUtil.contains(canonical, resolved, rules)) return resolved
    return rules.resolve(workingDirectory.absolute, rules.relative(canonical, resolved))
  })

/** The missing file a dangling symlink leads to, with its parent's links resolved. Fails when that parent is missing. */
const danglingDestination = (
  environment: Environment.Interface,
  link: string,
  hops = MAX_LINK_HOPS,
): Effect.Effect<string, Environment.NotFound | Environment.Failed> =>
  Effect.gen(function* () {
    const files = environment.files
    const rules = environment.path
    if (!files.realpath || !files.readlink)
      return yield* new Environment.Failed({ path: link, cause: new Error("Cannot resolve the symlink's target") })
    if (hops === 0)
      return yield* new Environment.Failed({
        path: link,
        cause: Object.assign(new Error("ELOOP: too many symbolic links encountered"), { code: "ELOOP" }),
      })
    const text = yield* files.readlink(link)
    const parts = linkTarget(environment, link, text)
    if (parts === undefined) return yield* new Environment.NotFound({ path: link })
    const parent = yield* files.realpath(parts.directory)
    const next = rules.join(parent, parts.name)
    const info = yield* statOption(files, next)
    return info?.type === "symlink" ? yield* danglingDestination(environment, next, hops - 1) : next
  })

// Splits a symlink target into its parent directory and final name without normalizing "..", so realpath follows the
// operating system's own resolution (and rejects empty, "." and ".." names and trailing separators).
const linkTarget = (environment: Environment.Interface, link: string, text: string) => {
  const rules = environment.path
  const name = rules.basename(text)
  if (
    name === "" ||
    name === "." ||
    name === ".." ||
    text.endsWith(rules.sep) ||
    (rules.sep === "\\" && text.endsWith("/"))
  )
    return
  const directory = rules.dirname(text)
  if (rules.sep !== "\\") {
    if (text.startsWith("/")) return { directory, name }
    return { directory: joinRaw(rules, rules.dirname(link), directory), name }
  }
  const parsed = rules.parse(text)
  if (parsed.root === "") return { directory: joinRaw(rules, rules.dirname(link), directory), name }
  if (/^[A-Za-z]:$/.test(parsed.root)) return
  if (/^[\\/]$/.test(parsed.root))
    return { directory: rules.parse(rules.dirname(link)).root + directory.replace(/^[\\/]+/, ""), name }
  return { directory, name }
}

const joinRaw = (rules: path.PlatformPath, base: string, part: string) => {
  const separated = base.endsWith(rules.sep) || (rules.sep === "\\" && base.endsWith("/"))
  return separated ? base + part : base + rules.sep + part
}

const read = (handle: Handle) =>
  call("open", handle.name, () =>
    Effect.gen(function* () {
      const files = handle.target.environment.files
      const absolute = handle.target.absolute
      if (handle.range !== undefined) {
        if (handle.range.length > MAX_READ_BYTES)
          return yield* Effect.fail(readTooLarge(handle.name, handle.range.length))
        const result = yield* files.read(absolute, handle.range)
        // A plain Uint8Array over the same memory: a driver may give a Buffer, which Bun's `bytes()` never does.
        return new Uint8Array(result.bytes.buffer, result.bytes.byteOffset, result.bytes.byteLength)
      }
      const info = yield* followed(files, absolute)
      if (info.type === "directory") return yield* new Environment.WrongKind({ path: absolute, actual: info.type })
      return yield* readWhole(files, absolute, handle.name, info.size)
    }),
  )

// Psychoscript copies the buffer into the program. Only shared or partial views need a copy here.
const arrayBuffer = (bytes: Uint8Array) =>
  bytes.buffer instanceof ArrayBuffer && bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength
    ? bytes.buffer
    : bytes.slice().buffer

// As in Bun, only a file exists: a directory doesn't.
const exists = (handle: Handle) =>
  call("access", handle.name, () =>
    Environment.typeFollowing(handle.target.environment.files, handle.target.absolute).pipe(
      Effect.map((type) => type === "file"),
      Effect.catchTag("Environment.NotFound", () => Effect.succeed(false)),
    ),
  )

// The part of Node's Stats that the file's environment can tell.
const stat = (handle: Handle) =>
  call("stat", handle.name, () =>
    Effect.map(followed(handle.target.environment.files, handle.target.absolute), (info) => ({
      size: info.size,
      mtimeMs: info.mtimeMs,
      mtime: new Date(info.mtimeMs),
      isFile: () => info.type === "file",
      isDirectory: () => info.type === "directory",
      isSymbolicLink: () => info.type === "symlink",
    })),
  )

// What a path leads to, through a symlink: reading zero bytes resolves one. A directory behind a link keeps the
// link's own size.
export const followed = (files: Environment.Files, absolute: string) =>
  Effect.flatMap(files.stat(absolute), (own) =>
    own.type !== "symlink"
      ? Effect.succeed(own)
      : files.read(absolute, { offset: 0, length: 0 }).pipe(
          Effect.map((result) => result.info),
          Effect.catchTag("Environment.WrongKind", (error) => Effect.succeed({ ...own, type: error.actual })),
        ),
  )

// As in Bun, `delete` removes a file, never a directory. It holds the file's mutation lock, as a patch that deletes
// a file does.
const remove = (handle: Handle) =>
  call("unlink", handle.name, (host) =>
    Effect.gen(function* () {
      const info = yield* handle.target.environment.files.stat(handle.target.absolute)
      if (info.type === "directory")
        return yield* new Environment.WrongKind({ path: handle.target.absolute, actual: info.type })
      yield* host.fileWrite.authorize(handle.target, host.context)
      yield* handle.target.environment.files.remove(handle.target.absolute)
      // Removing a file builds no diff, so the change is recorded without counts.
      yield* CodeModeDiffs.record({ file: handle.target.resource, status: "deleted" })
    }).pipe(host.fileMutation.withLock([handle.target])),
  )

// `Bun.write`: the bytes written. The destination is a path or a BunFile; the data is text, bytes, a BunFile to copy,
// or a response, whose body is read here. Like Bun, it creates missing parent directories unless `createPath` is false.
const writeTo = (destination: unknown, data: unknown, options?: { readonly createPath?: boolean }) => {
  supports("Bun.write", options, ["createPath"])
  const to = typeof destination === "string" || destination instanceof URL ? toPath(destination) : handleOf(destination)
  if (to === undefined) throw new TypeError("Bun.write expects a path or a BunFile to write to.")
  return write(to, data, options?.createPath !== false)
}

const write = (to: string | Handle, data: unknown, parents = true) => {
  const from = handleOf(data)
  // A copy asks edit without a diff of the file.
  return (from ? read(from) : contents(data)).pipe(
    Effect.flatMap((bytes) => put(to, bytes, { parents, diff: from === undefined })),
  )
}

// Writes exactly these bytes, with no formatting and no BOM handling, after asking edit permission. The request shows
// the change as a diff when both sides are text, like the write tool's. An append never reads the file: its diff
// shows only what it adds. Like an edit, it holds the file's mutation lock from reading the file to writing it, and
// writes through `FileMutation`.
const put = (
  to: string | Handle,
  bytes: Uint8Array,
  options: { readonly parents?: boolean; readonly diff?: boolean; readonly append?: boolean },
) =>
  call("open", typeof to === "string" ? to : to.name, (host) =>
    Effect.gen(function* () {
      const target = typeof to === "string" ? yield* host.fileWrite.target(to, host.context) : to.target
      const destination = yield* linkDestination(host, target)
      const targets = destination === target ? [target] : [target, destination]
      return yield* Effect.gen(function* () {
        const type = yield* typeOf(destination.environment.files, destination.absolute)
        if (type === "directory") return yield* new Environment.WrongKind({ path: destination.absolute, actual: type })
        if (
          type === undefined &&
          !options.parents &&
          (yield* typeOf(destination.environment.files, destination.environment.path.dirname(destination.absolute))) ===
            undefined
        )
          return yield* new Environment.NotFound({ path: destination.absolute })
        const after = options.diff ? text(bytes) : undefined
        const before =
          after === undefined || options.append || type === undefined
            ? ""
            : text((yield* destination.environment.files.read(destination.absolute)).bytes)
        const status = type === undefined ? "added" : "modified"
        const preview =
          after !== undefined && before !== undefined ? fileDiff(target.resource, before, after, status) : undefined
        yield* host.fileWrite.authorize(targets, host.context, preview)
        yield* options.append
          ? host.fileMutation.append({ target: destination, content: bytes })
          : host.fileMutation.write({ target: destination, content: bytes })
        // The run's record reuses the request's diff. An append's diff starts at an empty file, so only its counts hold.
        yield* options.append
          ? CodeModeDiffs.appended(target, status, after)
          : CodeModeDiffs.written(target, status, preview)
        return bytes.byteLength
      }).pipe(host.fileMutation.withLock(targets))
    }),
  )

const typeOf = (files: Environment.Files, absolute: string) =>
  files.stat(absolute).pipe(
    Effect.map((info) => info.type),
    Effect.catchTag("Environment.NotFound", () => Effect.undefined),
  )

// Bytes as text when they are valid UTF-8.
export const text = (bytes: Uint8Array) =>
  isUtf8(bytes) ? Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString() : undefined

/** A BunFile given as a `fetch` body, read to a Blob of its type, which Bun sends as the Content-Type. Any other value is left as it is. */
export const body = <A>(value: A) => {
  const from = handleOf(value)
  if (!from) return Effect.succeed(value)
  return Effect.map(read(from), (bytes) => new Blob([owned(bytes)], { type: from.type }))
}

// A Blob part can't be backed by a SharedArrayBuffer, which a workspace provider's driver may return. Other bytes go in as they are: Blob copies them itself.
export const owned = (bytes: Uint8Array) =>
  bytes.buffer instanceof ArrayBuffer
    ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
    : new Uint8Array(bytes)

const handleOf = (value: unknown) => {
  const bytes = method(value, "bytes")
  return bytes && handles.get(bytes)
}

// Only a host function crosses back from a program, so a `bytes`, `arrayBuffer` or `text` function here is one a host
// value came with, such as a `fetch` response's.
const contents = (data: unknown) => {
  const given = toBytes(data)
  if (given) return Effect.succeed(given)
  const body = method(data, "bytes") ?? method(data, "arrayBuffer") ?? method(data, "text")
  if (!body) return Effect.fail(unwritable())
  return Effect.tryPromise({ try: async (): Promise<unknown> => body(), catch: (error) => error }).pipe(
    Effect.flatMap((result) => {
      const bytes = toBytes(result)
      return bytes ? Effect.succeed(bytes) : Effect.fail(unwritable())
    }),
  )
}

const unwritable = () =>
  new TypeError(
    "Bun.write expects a string, a Uint8Array, an ArrayBuffer, a BunFile, or a Response as the data to write.",
  )

// A value from a program is a plain copy, so its functions are among its own entries.
export const method = (value: unknown, key: string) => {
  if (typeof value !== "object" || value === null || ArrayBuffer.isView(value) || value instanceof ArrayBuffer)
    return undefined
  const found: unknown = Object.entries(value).find(([name]) => name === key)?.[1]
  return typeof found === "function" ? found : undefined
}

// Like Bun, a number or a boolean is written as its text.
const toBytes = (value: unknown) => {
  if (typeof value === "string") return Buffer.from(value)
  if (typeof value === "number" || typeof value === "boolean") return Buffer.from(String(value))
  if (value instanceof Uint8Array) return value
  if (value instanceof ArrayBuffer) return new Uint8Array(value)
}

// As `text()` does in Bun: UTF-8 without a leading byte order mark.
export const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes)

// A subset of Bun's FileSink. Chunks collect here until a flush: the first replaces the file and later ones append to
// it, so a long write asks edit once per flush, with what that flush adds, not once per chunk. Bun's own sink writes
// over the start of an existing file without truncating it; this one replaces the file. As in Bun, a missing parent
// directory fails the flush.
const writer = (handle: Handle, options?: { readonly highWaterMark?: number }) => {
  supports("A file writer", options, ["highWaterMark"])
  const chunks: Array<Uint8Array> = []
  let buffered = 0
  let started = false
  const flush = () =>
    Effect.suspend(() => {
      if (chunks.length === 0) return Effect.succeed(0)
      return put(handle, Buffer.concat(chunks), { diff: true, append: started }).pipe(
        Effect.tap(() =>
          Effect.sync(() => {
            started = true
            chunks.length = 0
            buffered = 0
          }),
        ),
      )
    })
  return {
    write: (chunk: unknown) => {
      const bytes =
        typeof chunk === "string" || chunk instanceof Uint8Array || chunk instanceof ArrayBuffer
          ? toBytes(chunk)
          : undefined
      if (!bytes) throw new TypeError("A file writer takes a string, a Uint8Array, or an ArrayBuffer.")
      chunks.push(bytes)
      buffered += bytes.byteLength
      return buffered < (options?.highWaterMark ?? Infinity) ? bytes.byteLength : Effect.as(flush(), bytes.byteLength)
    },
    flush,
    end: flush,
  }
}

type ScanOptions = {
  readonly cwd?: string
  readonly dot?: boolean
  readonly absolute?: boolean
  readonly onlyFiles?: boolean
}

// `scan` and `scanSync` both give an array, which `for` and `for await` both take. As in Bun without `followSymlinks`, a symlink is neither a file nor a directory to
// look inside: only `onlyFiles: false` lists one.
const scan = (pattern: string, input?: string | ScanOptions) => {
  const options = typeof input === "string" ? { cwd: input } : input
  supports("A Bun.Glob scan", options, ["cwd", "dot", "absolute", "onlyFiles"])
  const cwd = options?.cwd ?? "."
  return call("scandir", cwd, (host) =>
    Effect.gen(function* () {
      const entries = (yield* glob(host, pattern, cwd, options?.dot === true)).filter(
        (entry) => options?.onlyFiles === false || entry.type === "file",
      )
      return entries.map((entry) => (options?.absolute === true ? entry.absolute : entry.path))
    }),
  )
}

// The entries under `cwd` that a pattern matches, each by its path as the pattern names it, without a leading `./`.
const glob = (host: Host, given: string, cwd: string, dot: boolean) =>
  Effect.gen(function* () {
    const parsed = EnvironmentPath.parse(given)
    // When the pattern itself names an environment (`win:C:/repo/**/*.ts`, `pro:/work/**/*.ts`), resolve its anchor so
    // that target environment — not `cwd`'s — governs path rules, listing, walking, and result paths.
    const anchor = parsed
      ? yield* host.access.resolve({
          path: EnvironmentPath.format(parsed.environment, patternAnchor(parsed.path)),
          kind: "directory",
        })
      : undefined
    const prefixed =
      parsed !== undefined &&
      anchor !== undefined &&
      anchor.environment.id === parsed.environment &&
      (anchor.machine === parsed.environment ||
        !anchor.environment.path.basename(anchor.absolute).startsWith(`${parsed.environment}:`))
    const origin = prefixed ? anchor : yield* host.access.resolve({ path: cwd, kind: "directory" })
    // The rules of the environment the pattern targets, so Windows drives and backslashes are read there, not here.
    const rules = origin.environment.path
    const raw = prefixed ? stripHome(rules, parsed.path) : given
    const pattern = (rules.sep === "\\" ? raw.replaceAll("\\", "/") : raw).replace(/^(\.\/)+/, "")
    const segments = pattern.split("/")
    const wild = segments.findIndex((segment) => /[*?[\]{}()!+@]/.test(segment))
    // The fixed part of the pattern is where listing starts. An absolute pattern keeps its root and gives absolute
    // paths. Bun scans are filesystem reads, independent of the glob tool's permission. Ask read permission for
    // the listing root, and external-directory approval where it lists outside the project.
    const absolute = rules.isAbsolute(pattern)
    const prefix = (wild < 0 ? segments : segments.slice(0, wild)).join("/")
    const fixed = absolute && !rules.isAbsolute(prefix) ? rules.parse(pattern).root : prefix || "."
    // When either the pattern or `cwd` explicitly named an environment, resolve `fixed` against that resolved target's
    // place so UNC roots stay whole, drive-root wildcards stay on that machine, and Windows normalization never mangles
    // typed prefixes like `local:/repo`. Otherwise keep the relative form so permission resources stay relative to the
    // session's current directory.
    const explicit = prefixed || EnvironmentPath.parse(cwd) !== undefined
    const listing = explicit || absolute ? fixed : rules.join(cwd, fixed)
    const target = yield* host.access.resolve({
      path: !explicit && rules.sep === "\\" ? rules.normalize(listing) : listing,
      ...(explicit ? { base: { absolute: origin.absolute, environment: { id: origin.environment.id } } } : {}),
      kind: "directory",
    })
    yield* host.access.authorizeExternal([target], host.context)
    yield* host.permission.assert(
      {
        action: "read",
        resources: [target.resource],
        save: [FileAccess.always(target)],
        metadata: { root: cwd },
        ...Permission.invocation(host.context),
      },
      { aliases: FileAccess.aliases([target]) },
    )
    const root = target.absolute
    // An absolute result must be addressable again: a file on another machine, or matched by an explicit environment
    // prefix, carries its environment name, as a tool path does.
    const prefixID = prefixed ? target.environment.id : target.machine
    const formatAbsolute = (value: string) =>
      prefixID === undefined ? value : EnvironmentPath.resource(prefixID, value, rules)
    if (wild < 0) {
      const type = yield* typeOf(target.environment.files, root)
      if (type === undefined) return []
      const formatted = formatAbsolute(root)
      return [
        {
          path: prefixed ? formatted : rules.sep === "\\" && pattern !== "" ? rules.normalize(pattern) : pattern,
          absolute: formatted,
          type,
        },
      ]
    }
    const entries = yield* walk(target.environment, root, {
      // Deep enough for every segment after the fixed part; `**` can match any depth.
      depth: pattern.includes("**") ? Infinity : segments.length - wild,
      // Without `dot`, only a segment that names a leading dot itself matches inside a hidden directory.
      hidden: dot || segments.slice(wild).some((segment) => /(^|[{,(|])\./.test(segment)),
    }).pipe(
      // As in Bun, a fixed part that isn't a directory matches nothing, while a `cwd` that isn't one fails.
      Effect.catchTags({
        "Environment.NotFound": (error) => (wild > 0 ? Effect.succeed([]) : Effect.fail(error)),
        "Environment.WrongKind": (error) => (wild > 0 ? Effect.succeed([]) : Effect.fail(error)),
      }),
    )
    const matches = Glob.matcher(pattern, { dot })
    return entries.flatMap((entry) => {
      const full = rules.join(root, entry.path)
      // Paths relative to `origin`, or absolute for an absolute pattern, by the rules of the machine they are on.
      const matched = absolute ? full : rules.join(rules.relative(origin.absolute, root), entry.path)
      if (!matches(rules.sep === "\\" ? matched.replaceAll("\\", "/") : matched)) return []
      const formatted = formatAbsolute(full)
      return [{ path: prefixed ? formatted : matched, absolute: formatted, type: entry.type }]
    })
  })

// Keeps a home-prefixed pattern relative to `origin` (already resolved to home by `anchor`) so glob metacharacters in
// the resolved home path never split `fixed` or alter `Glob.matcher`.
const stripHome = (rules: path.PlatformPath, value: string) => {
  if (value === "~") return "."
  if (value.startsWith("~/") || (rules.sep === "\\" && value.startsWith("~\\"))) return value.slice(2) || "."
  return value
}

/** The minimal rooted portion of an environment-prefixed pattern, used to resolve the target environment and rules. */
const patternAnchor = (value: string) => {
  if (value.startsWith("~\\")) return "~\\"
  if (value === "~" || value.startsWith("~/")) return "~"
  if (/^[A-Za-z]:[\\/]/.test(value)) return value.slice(0, 3)
  if (value.startsWith("\\\\")) return path.win32.parse(value).root
  if (value.startsWith("/")) return "/"
  return value
}

type Entry = { readonly path: string; readonly type: Environment.FileType }

// Lists `depth` levels below `directory`: 1 is its own entries, Infinity everything. It goes into a directory whose
// name starts with a dot only when `hidden` is set. It walks with the target environment's rules, and names each entry
// with forward slashes so a pattern written that way matches wherever the files are.
const walk = (
  environment: Environment.Interface,
  directory: string,
  options: { readonly depth: number; readonly hidden: boolean },
  prefix = "",
): Effect.Effect<Array<Entry>, Environment.NotFound | Environment.WrongKind | Environment.Failed> =>
  environment.files.list(environment.path.join(directory, prefix)).pipe(
    Effect.flatMap((entries) =>
      Effect.forEach(entries, (entry) => {
        const item = { path: prefix === "" ? entry.name : `${prefix}/${entry.name}`, type: entry.type }
        if (options.depth <= 1 || entry.type !== "directory" || (!options.hidden && entry.name.startsWith(".")))
          return Effect.succeed([item])
        return walk(environment, directory, { ...options, depth: options.depth - 1 }, item.path).pipe(
          Effect.map((inside) => [item, ...inside]),
        )
      }),
    ),
    Effect.map((items) => items.flat()),
  )

// Only part of Bun's options are implemented. Naming another fails, since ignoring it would give a wrong result.
const supports = (api: string, options: object | undefined, supported: ReadonlyArray<string>) => {
  const unsupported = Object.keys(options ?? {}).find((key) => !supported.includes(key))
  if (unsupported === undefined) return
  throw new TypeError(
    `${api} does not support the "${unsupported}" option in Code Mode. Supported options: ${supported.join(", ")}.`,
  )
}

export const toPath = (input: string | URL) =>
  typeof input === "string" && !input.startsWith("file:") ? input : fileURLToPath(input)

const messages = {
  ENOENT: "no such file or directory",
  EISDIR: "illegal operation on a directory",
  ENOTDIR: "not a directory",
}

export const nodeError = (error: unknown, syscall: string, file: string) => {
  const code = codeOf(error)
  if (code)
    return Object.assign(new Error(`${code}: ${messages[code]}, ${syscall} '${file}'`), {
      code,
      errno: -constants.errno[code],
      syscall,
      path: file,
    })
  if (error instanceof Environment.Failed && error.cause instanceof Error) return error.cause
  return error
}

const codeOf = (error: unknown) => {
  if (error instanceof Environment.NotFound) return "ENOENT"
  if (error instanceof Environment.WrongKind) return error.actual === "directory" ? "EISDIR" : "ENOTDIR"
}

// Bun's MIME types for common extensions, with the charset Bun adds to some text types.
const types = Object.fromEntries(
  Object.entries({
    "text/plain;charset=utf-8": ["txt", "log", "ini"],
    "text/javascript;charset=utf-8": ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"],
    "application/json;charset=utf-8": ["json", "map"],
    "text/html;charset=utf-8": ["html", "htm"],
    "text/css;charset=utf-8": ["css"],
    "text/markdown": ["md"],
    "text/csv": ["csv"],
    "text/yaml": ["yaml", "yml"],
    "application/toml": ["toml"],
    "application/xml": ["xml"],
    "application/pdf": ["pdf"],
    "application/zip": ["zip"],
    "application/gzip": ["gz"],
    "application/x-tar": ["tar"],
    "application/wasm": ["wasm"],
    "image/svg+xml": ["svg"],
    "image/png": ["png"],
    "image/jpeg": ["jpg", "jpeg"],
    "image/gif": ["gif"],
    "image/webp": ["webp"],
    "image/avif": ["avif"],
    "image/x-icon": ["ico"],
    "audio/mpeg": ["mp3"],
    "audio/x-wav": ["wav"],
    "video/mp4": ["mp4"],
    "video/webm": ["webm"],
    "font/woff": ["woff"],
    "font/woff2": ["woff2"],
    "font/ttf": ["ttf"],
    "font/otf": ["otf"],
  }).flatMap(([type, extensions]) => extensions.map((extension) => [extension, type])),
)

export const mime = (name: string) => types[path.extname(name).slice(1).toLowerCase()] ?? "application/octet-stream"

/**
 * A subset of Bun's file APIs, over the session's files and with the permissions the file tools ask.
 * @deprecated Kept silently registered for backward compatibility; use `CodeModeFile.extension` (`file(path)`).
 */
export const extension = Extension.make({
  name: "bun",
  modules: { bun: "Bun" },
  globals: {
    Bun: {
      file: open,
      write: Host.fn((args) => writeTo(args[0], args[1], args[2] as { readonly createPath?: boolean } | undefined), {
        type: "async",
        takesFunctions: true,
      }),
      Glob: Host.fn(
        (args) => {
          const pattern = args[0]
          if (typeof pattern !== "string") throw new TypeError("Bun.Glob expects a pattern string.")
          const matches = Glob.matcher(pattern)
          return {
            scan: (options?: string | ScanOptions) => scan(pattern, options),
            scanSync: (options?: string | ScanOptions) => scan(pattern, options),
            // As in Bun, `match` takes a dot file that a scan without `dot` leaves out.
            match: (name: string) => matches(name),
          }
        },
        { constructible: true },
      ),
    },
  },
})

/** What to show for a Bun call: the file tool it stands in for, or else the function and its path or pattern. */
export const display = (
  name: string,
  args: ReadonlyArray<unknown>,
): { tool: string; input: Record<string, string> } => {
  const path = handleOf(args[0])?.name ?? String(args[0])
  const from = handleOf(args[1])?.name
  if (name === "Bun.file") return { tool: "read", input: { path } }
  if (name === "Bun.Glob") return { tool: "glob", input: { pattern: path } }
  if (name === "Bun.write") return { tool: "write", input: from === undefined ? { path } : { path, from } }
  return { tool: "Bun", input: { method: name.slice(name.lastIndexOf(".") + 1), path } }
}
