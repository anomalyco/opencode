export * as EnvironmentPath from "./path.js"

import { Machine } from "@opencode/schema/machine"
import { Workspace } from "@opencode/schema/workspace"
import { Effect, Schema } from "effect"
import type { PlatformPath } from "node:path"
import { Environment } from "./index.js"

export interface Parsed {
  readonly environment: Environment.ID
  /** The rest as written, `/...`, `~...`, or a drive or backslash path: locating a path owner checks and normalizes it. */
  readonly path: string
}

/** No paired machine has this name; re-exported as `Machines.NotFound`. */
export class NotFound extends Schema.TaggedError<NotFound>()("Machines.NotFound", {
  machine: Environment.ID,
}) {
  override get message() {
    return `No machine named ${JSON.stringify(this.machine)}.`
  }
}

export class NotAbsolute extends Schema.TaggedError<NotAbsolute>()("Machine.NotAbsolute", {
  machine: Environment.ID,
  /** The machine runs Windows, where an absolute path starts at a drive. */
  windows: Schema.optionalKey(Schema.Boolean),
}) {
  override get message() {
    const absolute = this.windows ? `${this.machine}:C:\\…` : `${this.machine}:/…`
    return `Machine paths are absolute or start with ~/: write ${absolute} or ${this.machine}:~/… (for a local folder with that name, start with ./)`
  }
}

const isWorkspaceID = Schema.is(Workspace.ID)
const isMachineName = Schema.is(Machine.Name)

const isReservedPrefix = (name: string) => name === Environment.localID || isWorkspaceID(name)

const isEnvironmentPrefix = (name: string) => isReservedPrefix(name) || isMachineName(name)

// Machine-like prefixes (2+ chars, no path separators, including uppercase or underscore typos like `GPU:/work/x`)
// paired with a clearly rooted rest (excluding URLs `//...`) are refused by `typed` so typos never silently fall back
// to a local path under cwd.
const MACHINE_LIKE_PREFIX = /^[A-Za-z][A-Za-z0-9._-]{1,62}$/
const ROOTED_REST = /^(?:\/(?!\/)|~|[A-Za-z]:[\\/]|\\)/

/** Splits `prefix:rest` when the prefix has at least two characters (never a bare Windows drive such as `C:`). */
const splitColon = (text: string) => {
  const colon = text.indexOf(":")
  if (colon <= 1) return
  return { prefix: text.slice(0, colon), path: text.slice(colon + 1) }
}

// A machine may be Windows, so a drive or backslash path there (`win:C:\…`, `win:\\server\…`) is read as its own
// and locating it checks it by the machine's rules. On a Windows host a drive or UNC path is rooted too (`local:C:\…`,
// `local:\\server\…`). A workspace sandbox and any other host resolve one as relative, so it stays refused there.
const rooted = (named: Parsed) =>
  named.path.startsWith("/") ||
  named.path.startsWith("~") ||
  (isMachineName(named.environment) && /^(?:[A-Za-z]:[\\/]|\\)/.test(named.path)) ||
  (named.environment === Environment.localID &&
    process.platform === "win32" &&
    /^(?:[A-Za-z]:[\\/]|\\\\)/.test(named.path))

/**
 * Splits `local:/a`, `gpu:/work/a`, `gpu:~/a`, `win:C:\a`, or `wrk_...:/workspace` into an environment and the rest.
 * A bare Windows drive (`C:\a`) or any URL (`skill://`, `https://`) is not an environment path.
 */
export const parse = (text: string): Parsed | undefined => {
  const parts = splitColon(text)
  if (!parts || parts.path.startsWith("//") || !isEnvironmentPrefix(parts.prefix)) return
  const named = { environment: Environment.ID.make(parts.prefix), path: parts.path }
  return rooted(named) ? named : undefined
}

/**
 * Formats an addressable path or permission resource in `environment`. Windows drive paths use forward slashes to
 * match local Windows resources; UNC shares keep backslashes so `parse` reads them back (it rejects `://`).
 */
export const resource = (environment: Environment.ID, value: string, rules: PlatformPath) => {
  if (rules.sep !== "\\") return format(environment, value)
  const native = rules.normalize(value)
  return format(environment, /^[A-Za-z]:[\\/]/.test(native) ? native.replaceAll("\\", "/") : native)
}

/**
 * Reads text someone typed: an environment path, or nothing when it is a plain path in the current environment.
 * Non-rooted `name:relative` text is refused for reserved environment prefixes (`local:`, `wrk_...:`) and
 * known paired machines, and invalid/uppercase machine-like rooted prefixes (e.g. `GPU:/work/x`) are refused
 * so typos never silently resolve locally under cwd.
 */
export const typed = Effect.fnUntraced(function* (text: string, has: (id: Environment.ID) => Effect.Effect<boolean>) {
  const parts = splitColon(text)
  if (!parts || parts.path.startsWith("//")) return
  if (isEnvironmentPrefix(parts.prefix)) {
    const named = { environment: Environment.ID.make(parts.prefix), path: parts.path }
    if (rooted(named)) return named
    if (yield* has(named.environment)) return yield* new NotAbsolute({ machine: named.environment })
    return
  }
  if (MACHINE_LIKE_PREFIX.test(parts.prefix) && ROOTED_REST.test(parts.path))
    return yield* new NotFound({ machine: Environment.ID.make(parts.prefix) })
})

/** An environment path's text: what `parse` reads back. */
export const format = (environment: Environment.ID, path: string) => `${environment}:${path}`

/** A local path's text, kept from reading as an environment path via a leading `./`. */
export const local = (path: string, options?: { readonly reservedOnly?: boolean }) => {
  const parsed = parse(path)
  if (!parsed) return path
  if (options?.reservedOnly && !isReservedPrefix(parsed.environment)) return path
  return `./${path}`
}
