export * as FileAccess from "./file-access.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Array, Context, Effect, Layer, Schema } from "effect"
import path from "path"
import { Environments } from "./environments.js"
import { Environment } from "./environment/index.js"
import { EnvironmentPath } from "./environment/path.js"
import { Flag } from "./flag.js"
import { Location } from "./location.js"
import { Permission } from "./permission.js"
import { Project } from "./project.js"
import { AbsolutePath } from "./schema.js"
import type { SessionErrors } from "./session/error.js"
import type { Tool } from "./tool.js"

export const Kind = Schema.Literals(["file", "directory"])
export type Kind = typeof Kind.Type

export const ResolveInput = Schema.Struct({
  path: Schema.String,
  /** Selects the external approval boundary; it does not validate the target type. */
  kind: Kind.pipe(Schema.optional),
  /** The directory and machine the text was written in, for a path derived from an existing target. */
  base: Environment.Place.pipe(Schema.optional),
  /**
   * How far to look up `Target.real`; "follow" by default. "entry" is for acting on the path's own entry, as a delete
   * does, so a symlink at the end is not followed. "ignore" skips the lookup, for callers that never use it.
   */
  links: Schema.Literals(["follow", "entry", "ignore"]).pipe(Schema.optional),
})
export type ResolveInput = typeof ResolveInput.Type

export interface ExternalDirectoryAuthorization {
  readonly action: "external_directory"
  /** Lexical directory used as the external approval boundary. */
  readonly directory: AbsolutePath
  readonly resource: string
  readonly save?: string
}

export interface Target {
  readonly absolute: AbsolutePath
  /** Location-relative for internal paths, absolute for external paths. */
  readonly resource: string
  readonly externalDirectory?: ExternalDirectoryAuthorization
  /** Where the target lives. Tools act on the target through this, not through a captured Environment. */
  readonly environment: Environment.Interface
  /** The machine the file is on, when it is not on this server. */
  readonly machine?: Environment.ID
  /** Where symlinks in the path lead, when that is somewhere else. Set only for files on this server. */
  readonly real?: Target
}

const MAX_LINK_HOPS = 40

const hasSave = (
  item: ExternalDirectoryAuthorization,
): item is ExternalDirectoryAuthorization & { readonly save: string } => item.save !== undefined

export function externalDirectoryRequest(targets: readonly Target[]) {
  const external = Array.dedupeWith(
    targets.flatMap((target) => (target.externalDirectory ? [target.externalDirectory] : [])),
    (left, right) => left.resource === right.resource,
  )
  if (external.length === 0) return
  return {
    action: "external_directory",
    resources: external.map((item) => item.resource),
    save: external.every(hasSave) ? external.map((item) => item.save) : undefined,
  }
}

/**
 * Identifies a target's file: the same path in two environments is two files. The id's length comes first so no
 * id and path can read as another pair's key, and the keys of one environment sort as its paths do.
 */
export const key = (target: { readonly absolute: string; readonly environment: { readonly id: Environment.ID } }) =>
  `${target.environment.id.length}:${target.environment.id}:${target.absolute}`

/** The rule "always" saves for a file action: every file on the target's machine. */
export const always = (target: Target) => (target.machine ? EnvironmentPath.format(target.machine, "*") : "*")

/** Lexical absolute-path aliases for local targets whose permission resource is relative. */
export const aliases = (targets: readonly Target[]): Permission.Aliases =>
  Object.fromEntries(
    targets.flatMap((target): [string, readonly string[]][] => {
      if (target.machine !== undefined) return []
      const formatted = formatPath(target.absolute, target.environment.path)
      return formatted === target.resource ? [] : [[target.resource, [formatted]]]
    }),
  )

/** The parent directory of a resolved target, as a `Place` for resolving sibling paths in the same environment. */
export const parent = (target: {
  readonly absolute: string
  readonly environment: { readonly id: Environment.ID; readonly path: path.PlatformPath }
}): Environment.Place => ({
  absolute: AbsolutePath.make(target.environment.path.dirname(target.absolute)),
  environment: { id: target.environment.id },
})

export type Invocation = Pick<Tool.Context, "sessionID" | "agent" | "messageID" | "id">

/**
 * Applies deny rules to where these targets' symlinks lead. Everything else about a request follows the path as written,
 * so a link never adds a prompt; it only can't be used to get around a deny.
 */
export const authorizeLinked = Effect.fn("FileAccess.authorizeLinked")(function* (
  permission: Permission.Interface,
  action: "external_directory" | "read" | "edit",
  targets: readonly Target[],
  context: Invocation,
) {
  const linked = targets.flatMap((target) => (target.real ? [target.real] : []))
  const resources = linked.flatMap((target) => {
    if (action !== "external_directory") return [target.resource]
    return target.externalDirectory ? [target.externalDirectory.resource] : []
  })
  if (resources.length === 0) return
  yield* permission.assertNotDenied(
    { action, resources: [...new Set(resources)], ...Permission.invocation(context) },
    { ...(action === "external_directory" ? {} : { aliases: aliases(linked) }), rulesOnly: true },
  )
})

export interface ReadOptions {
  /** A target already authorized by this invocation, used for filename recovery. */ readonly siblingOf: Target
}

export interface Interface {
  /**
   * Where a typed path points, from its text: no disk is touched and no machine is called. A path on a machine follows
   * the path rules of that machine's live hello, held in memory, and one that starts at its home takes the home from
   * it. It fails when the machine is offline, when the path is not absolute by those rules, and for a home path on an
   * unknown machine.
   */
  readonly locate: (path: string, base?: Environment.Place) => Effect.Effect<Environment.Place, Environment.Failed>
  /** Resolve a path and its permission resources, and where its symlinks lead, without requesting approval. */
  readonly resolve: (input: ResolveInput) => Effect.Effect<Target, Environment.Failed>
  /** Approve external directories in one batch, preserving first-seen resource order. Links may not lead to a denied one. */
  readonly authorizeExternal: (
    targets: readonly Target[],
    context: Invocation,
    metadata?: Permission.AssertInput["metadata"],
  ) => Effect.Effect<void, Environment.Failed | Permission.Error | SessionErrors.NotFoundError>
  /** Resolve a read target and obtain external-directory approval before read approval. */
  readonly authorizeRead: (
    file: string,
    context: Invocation,
    options?: ReadOptions,
  ) => Effect.Effect<Target, Environment.Failed | Permission.Error | SessionErrors.NotFoundError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileAccess") {}

/** Expand a leading ~ and normalize Windows shell paths before lexical resolution. */
export const resolvePath = (directory: string, input: string, home = Global.Path.home) =>
  path.resolve(directory, FSUtil.expandHome(FSUtil.windowsPath(input), home))

/**
 * Where a path leads once its symlinks are followed, one `lstat` per component. `realpath` can't do this: it fails for
 * files that don't exist yet, and on macOS it may return another name of a hard-linked file. With `entry` the last
 * component is not followed. macOS's own `/tmp`, `/var` and `/etc` links stay as written, as rules name them that way.
 */
const followLinks = Effect.fnUntraced(function* (
  files: Environment.Files,
  readlink: NonNullable<Environment.Files["readlink"]>,
  rules: path.PlatformPath,
  absolute: string,
  entry: boolean,
) {
  const split = (text: string) => text.split(rules.sep === "\\" ? /[\\/]+/ : /\/+/).filter((part) => part !== "")
  const fail = (code: string) =>
    new Environment.Failed({ path: absolute, cause: Object.assign(new Error(`${code}: ${absolute}`), { code }) })
  const root = rules.parse(absolute).root
  const pending = split(absolute.slice(root.length))
  let current = root
  let missing = false
  let hops = 0
  while (pending.length > 0) {
    const part = pending.shift()!
    if (part === ".") continue
    if (part === "..") {
      // The operating system rejects `missing/..`, so it must not be collapsed into a path that exists.
      if (missing) return yield* fail("ENOENT")
      current = rules.dirname(current)
      continue
    }
    const next = rules.join(current, part)
    const info: Environment.FileInfo | undefined =
      missing || (entry && pending.length === 0)
        ? undefined
        : yield* files.stat(next).pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))
    if (info?.type !== "symlink") {
      missing = missing || info === undefined
      current = next
      continue
    }
    const text = yield* readlink(next).pipe(Effect.catchTag("Environment.NotFound", () => fail("ENOENT")))
    if (process.platform === "darwin" && current === "/" && text === `private/${part}`) {
      current = next
      continue
    }
    if (++hops > MAX_LINK_HOPS) return yield* fail("ELOOP")
    const linkRoot = rules.parse(text).root
    // `C:name` is relative to a drive's own working directory, which only the process that made the link knew.
    if (/^[A-Za-z]:$/.test(linkRoot)) return yield* fail("ENOENT")
    if (linkRoot !== "") current = rules.resolve(rules.parse(current).root, linkRoot)
    pending.unshift(...split(text.slice(linkRoot.length)))
  }
  return current
})

/** One spelling for macOS's `/private/tmp` and `/tmp`, for comparing paths only. */
const spelling = (value: string) =>
  process.platform === "darwin" ? value.replace(/^\/private\/(tmp|var|etc)(?=\/|$)/, "/$1") : value
interface Placed {
  readonly place: Environment.Place
  readonly target?: Environment.Interface
  readonly ready?: boolean
}

const slash = (value: string) => value.replaceAll("\\", "/")
const formatPath = (value: string, rules: path.PlatformPath) => (rules === path.win32 ? slash(value) : value)

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    const exists = (file: string) => Environment.exists(environment.files, file)
    const location = yield* Location.Service
    const currentWorkingDirectory = yield* Environment.workingDirectoryResolver
    const permission = yield* Permission.Service
    const flags = yield* Flag.Service
    const environments = yield* Environments.Service
    // Checks `id === Environment.localID` rather than `environment.local` so bare server Locations on runtimes without
    // a host OS (such as workerd) can still address remote workspaces and paired machines, while sandboxed workspace
    // Locations (`wrk_...`) stay confined to their own environment.
    const isServerLocation = environment.id === Environment.localID

    // Nothing on an offline machine is resolved or asked for: its files wait on its worker, and its path rules on the
    // worker's next hello. A cold workspace sandbox is not offline, it wakes on its first operation.
    const reachable = Effect.fnUntraced(function* (id: Environment.ID, text: string) {
      const availability = yield* environments.availability(id)
      if (availability._tag === "Unavailable")
        return yield* new Environment.Failed({ path: text, cause: availability.error })
      return availability._tag === "Ready"
    })

    // The flag and the working directory are read once per operation by `locate` and `resolve`, which both call this.
    const place = Effect.fnUntraced(function* (
      text: string,
      base: Environment.Place | undefined,
      enabled: boolean,
      workingDirectory: Environment.Place,
    ) {
      // Only text the model typed on the server's own Location can address another environment: a sandboxed workspace
      // Location stays confined to its own environment and cannot escape to `local:/...`, paired machines, or other
      // sandboxes. Text derived from a target is always a plain path in that target's environment.
      const crossEnvironment = enabled && isServerLocation
      const parsed =
        !base && crossEnvironment
          ? yield* EnvironmentPath.typed(text, environments.has).pipe(
              Effect.catchTag("Machine.NotAbsolute", (cause) =>
                Effect.flatMap(environments.get(cause.machine), (known) =>
                  Effect.fail(
                    known.path === path.win32
                      ? new EnvironmentPath.NotAbsolute({ machine: cause.machine, windows: true })
                      : cause,
                  ),
                ),
              ),
              Effect.mapError((cause) => new Environment.Failed({ path: text, cause })),
            )
          : undefined
      const from = base ?? workingDirectory
      const id = parsed?.environment ?? from.environment.id
      const sameEnvironment = id === environment.id
      const written = parsed?.path ?? text
      const origin = sameEnvironment && parsed ? location.directory : from.absolute
      if (sameEnvironment && environment.local) {
        return {
          place: {
            absolute: AbsolutePath.make(resolvePath(origin, written)),
            environment: { id },
          },
          target: environment,
        } satisfies Placed
      }
      // Non-local Locations (e.g. a workspace sandbox or bare workerd) and other environments follow their own path
      // rules (falling back to POSIX when unknown), never host Global.Path.home or host node:path. Only `~` and `~/`,
      // and `~\` on Windows, are expanded when the target environment exposes `home` (e.g. a paired machine's hello or
      // a sandbox with home). With the flag off no cross-environment home is asked for, so a base on another machine
      // refuses every `~`.
      const isHome = written === "~" || written.startsWith("~/") || written.startsWith("~\\")
      const target = sameEnvironment
        ? environment
        : crossEnvironment
          ? yield* environments
              .lookup(id)
              .pipe(
                Effect.catch((cause) =>
                  isHome ? Effect.fail(new Environment.Failed({ path: text, cause })) : Effect.undefined,
                ),
              )
          : undefined
      const ready = !sameEnvironment && target ? yield* reachable(id, text) : undefined
      const rules = target ? target.path : path.posix
      // A relative text is relative to the directory it was written in, which is the base when there is one and
      // otherwise the working directory itself: a session cwd in another environment is still a directory there.
      const resolved = yield* EnvironmentPath.resolvePrefixed({
        machine: id,
        written,
        rules,
        home: sameEnvironment || crossEnvironment ? target?.home : undefined,
        origin,
        requireAbsolute: parsed !== undefined,
      }).pipe(Effect.mapError((cause) => new Environment.Failed({ path: text, cause })))
      return {
        place: {
          absolute: AbsolutePath.make(resolved),
          environment: { id },
        },
        target,
        ready,
      } satisfies Placed
    })

    const workersEnabled = flags.enabled("devices")

    const locate = Effect.fn("FileAccess.locate")(function* (text: string, base?: Environment.Place) {
      const enabled = yield* workersEnabled
      return (yield* place(text, base, enabled, yield* currentWorkingDirectory)).place
    })

    const resolve = Effect.fn("FileAccess.resolve")(function* (input: ResolveInput) {
      const enabled = yield* workersEnabled
      const workingDirectory = yield* currentWorkingDirectory
      const located = yield* place(input.path, input.base, enabled, workingDirectory)
      const target = yield* lexical(located, input.kind, enabled, workingDirectory)
      const { files, path: rules } = target.environment
      const readlink = files.readlink
      if (!readlink || input.links === "ignore") return target
      const follow = (value: string, entry = false) => followLinks(files, readlink, rules, value, entry)
      const real = yield* follow(target.absolute, input.links === "entry")
      if (real === target.absolute) return target
      // Rules are written for the directory the user opened, so a file inside it keeps that directory's name even when
      // the directory is itself reached through a link.
      const worktree = rules.resolve(location.project.directory)
      const roots = [
        ...(workingDirectory.environment.id === target.environment.id ? [workingDirectory.absolute] : []),
        ...(target.environment.id === environment.id && worktree !== rules.parse(worktree).root ? [worktree] : []),
      ]
      const inside = yield* Effect.forEach(roots, (root) =>
        Effect.map(follow(root), (followed) =>
          FSUtil.contains(spelling(followed), spelling(real), rules)
            ? [rules.resolve(root, rules.relative(spelling(followed), spelling(real)))]
            : [],
        ),
      )
      const absolute = AbsolutePath.make(inside.flat()[0] ?? real)
      if (absolute === target.absolute) return target
      return {
        ...target,
        real: yield* lexical(
          { ...located, place: { absolute, environment: located.place.environment } },
          input.kind,
          enabled,
          workingDirectory,
        ),
      } satisfies Target
    })

    // A path's permission resources from its text alone, before any symlink in it is followed.
    const lexical = Effect.fnUntraced(function* (
      located: Placed,
      kind: Kind | undefined,
      enabled: boolean,
      workingDirectory: Environment.Place & { readonly environment: Pick<Environment.Interface, "id" | "path"> },
    ): Effect.fn.Return<Target, Environment.Failed> {
      // A machine path is another machine's absolute path: it is never internal to this Location and never this server's.
      if (located.place.environment.id !== environment.id) {
        const inside =
          located.place.environment.id === workingDirectory.environment.id &&
          FSUtil.contains(workingDirectory.absolute, located.place.absolute, workingDirectory.environment.path)
        return yield* machineTarget(located, kind, inside)
      }
      const rules = environment.path
      const format = (value: string) => formatPath(value, rules)
      const absolute = located.place.absolute
      const worktree = rules.resolve(location.project.directory)
      // A path that is textually under a cwd on another machine is still this server's own.
      const internal =
        (located.place.environment.id === workingDirectory.environment.id &&
          FSUtil.contains(workingDirectory.absolute, absolute, rules)) ||
        (worktree !== rules.parse(worktree).root && FSUtil.contains(worktree, absolute, rules))
      if (internal) {
        // The resource stays relative to the directory the path was written in; a cwd on another machine cannot name one.
        const base =
          located.place.environment.id === workingDirectory.environment.id
            ? workingDirectory.absolute
            : location.directory
        const relative = format(rules.relative(base, absolute) || ".")
        return {
          absolute,
          // Keep local folders named like environment paths distinct from cross-environment resources; reserved prefixes
          // (`local:`, `wrk_...:`) stay escaped even with `machines` off so saved rules never collide if it turns on.
          resource: EnvironmentPath.local(relative, { reservedOnly: !enabled }),
          environment,
        } satisfies Target
      }
      // Never wake a cold/lazy sandbox Location just to stat the approval boundary before permission is granted.
      const ready =
        environment.available &&
        (environment.local || (yield* environments.availability(environment.id))._tag === "Ready")
      return {
        absolute,
        resource: format(absolute),
        externalDirectory: yield* externalBoundary({
          absolute,
          targetEnvironment: environment,
          kind,
          ready,
        }),
        environment,
      } satisfies Target
    })

    const externalBoundary = Effect.fnUntraced(function* (input: {
      readonly absolute: AbsolutePath
      readonly targetEnvironment: Environment.Interface
      readonly machine?: Environment.ID
      readonly kind?: Kind
      readonly ready: boolean
    }): Effect.fn.Return<ExternalDirectoryAuthorization, Environment.Failed> {
      const rules = input.targetEnvironment.path
      const machine = input.machine
      const format = machine
        ? (value: string) => EnvironmentPath.resource(machine, value, rules)
        : (value: string) => formatPath(value, rules)
      const type =
        input.kind ??
        (input.ready
          ? yield* Environment.typeFollowing(input.targetEnvironment.files, input.absolute).pipe(
              Effect.catchTag("Environment.NotFound", () => Effect.undefined),
            )
          : undefined)
      // When a cold sandbox's target type is unknown, narrow the boundary to the path itself rather than widening
      // to its parent directory (which would match or save a wider rule such as `wrk_...:*` on "always").
      const narrowCold = !input.ready && type === undefined
      const directory = AbsolutePath.make(
        type === "directory" || narrowCold ? input.absolute : rules.dirname(input.absolute),
      )
      const contents = format(narrowCold ? input.absolute : rules.join(directory, "*"))
      const root =
        !machine && input.ready && input.targetEnvironment.id === environment.id
          ? yield* Project.root({ exists }, directory, undefined, rules)
          : undefined
      return {
        action: "external_directory",
        directory,
        resource: contents,
        ...(narrowCold ? {} : { save: root ? format(rules.join(root, "*")) : contents }),
      }
    })

    // A machine path carries the machine name in its resources so its rules never settle a local path's. It is
    // external unless it is inside the Session's own cwd there. Type detection runs over the machine's own files; a
    // saved rule is the directory's own glob, which is what was shown, rather than a search upward from this platform.
    const machineTarget = Effect.fnUntraced(function* (
      placed: Placed,
      kind: Kind | undefined,
      insideWorkingDirectory: boolean,
    ) {
      const targetPlace = placed.place
      const targetEnvironment =
        placed.target ??
        (yield* environments
          .lookup(targetPlace.environment.id)
          .pipe(Effect.mapError((cause) => new Environment.Failed({ path: targetPlace.absolute, cause }))))
      const resource = (value: string) =>
        EnvironmentPath.resource(targetPlace.environment.id, value, targetEnvironment.path)
      if (insideWorkingDirectory) {
        return {
          absolute: targetPlace.absolute,
          resource: resource(targetPlace.absolute),
          environment: targetEnvironment,
          machine: targetPlace.environment.id,
        } satisfies Target
      }
      // Never wake a cold/lazy sandbox just to stat the approval boundary before permission is granted.
      const ready = placed.ready ?? (yield* reachable(targetPlace.environment.id, targetPlace.absolute))
      return {
        absolute: targetPlace.absolute,
        resource: resource(targetPlace.absolute),
        externalDirectory: yield* externalBoundary({
          absolute: targetPlace.absolute,
          targetEnvironment,
          machine: targetPlace.environment.id,
          kind,
          ready,
        }),
        environment: targetEnvironment,
        machine: targetPlace.environment.id,
      } satisfies Target
    })

    const authorizeExternal = Effect.fn("FileAccess.authorizeExternal")(function* (
      targets: readonly Target[],
      context: Invocation,
      metadata?: Permission.AssertInput["metadata"],
    ) {
      yield* authorizeLinked(permission, "external_directory", targets, context)
      const request = externalDirectoryRequest(targets)
      if (!request) return
      const toInput = (item: NonNullable<ReturnType<typeof externalDirectoryRequest>>) => ({
        ...item,
        ...(metadata === undefined ? {} : { metadata }),
        ...Permission.invocation(context),
      })
      const coldInput = toInput(request)
      const narrowed = targets.filter(
        (target) =>
          target.externalDirectory !== undefined &&
          target.externalDirectory.save === undefined &&
          target.environment.available,
      )
      if (narrowed.length === 0) {
        yield* permission.assert(coldInput)
        return
      }
      const preAllowed = yield* permission.allows(coldInput)
      yield* permission.assert(coldInput)
      const warmed = yield* Effect.forEach(narrowed, (target) =>
        Effect.map(
          externalBoundary({
            absolute: target.absolute,
            targetEnvironment: target.environment,
            machine: target.machine,
            ready: true,
          }),
          (externalDirectory): Target => ({ ...target, externalDirectory }),
        ),
      )
      const warmRequest = externalDirectoryRequest(warmed)
      if (!warmRequest) return
      const warmInput = toInput(warmRequest)
      yield* preAllowed ? permission.assert(warmInput) : permission.assertNotDenied(warmInput)
    })

    const authorizeRead = Effect.fn("FileAccess.authorizeRead")(function* (
      file: string,
      context: Invocation,
      options?: ReadOptions,
    ) {
      // A local sibling keeps the Location's resolution exactly as without recovery; a machine's candidate has no
      // Location to resolve against, so it takes the machine and the sibling's directory.
      const base =
        options === undefined || options.siblingOf.environment.id === environment.id
          ? undefined
          : parent(options.siblingOf)
      const target = yield* resolve({ path: file, base, kind: options ? "file" : undefined })
      const sibling =
        options !== undefined &&
        target.environment.id === options.siblingOf.environment.id &&
        target.environment.path.dirname(target.absolute) ===
          options.siblingOf.environment.path.dirname(options.siblingOf.absolute)

      // Filename recovery shares the directory approval, but checks the recovered file's own read rules.
      if (sibling) yield* authorizeLinked(permission, "external_directory", [target], context)
      else yield* authorizeExternal([target], context)
      yield* authorizeLinked(permission, "read", [target], context)
      yield* permission.assert(
        {
          action: "read",
          resources: [target.resource],
          save: [always(target)],
          ...Permission.invocation(context),
        },
        { aliases: aliases([target]) },
      )
      return target
    })

    return Service.of({ locate, resolve, authorizeExternal, authorizeRead })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Environment.node, Environments.node, Flag.node, Location.node, Permission.node],
})
