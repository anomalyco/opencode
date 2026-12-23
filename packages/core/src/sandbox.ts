export * as Sandbox from "./sandbox.js"

import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import type { Entry } from "@opencode/schema/config"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Effect, PlatformError, Redacted, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { Failed, type Files } from "./environment/files.js"
import { which } from "./util/which.js"

/** True once any config layer sets `sandbox: true`. No later layer, project config included, can turn it back off. */
export const enabled = (entries: readonly Entry[]) =>
  entries.some((entry) => entry.type === "document" && entry.info.sandbox === true)

type Access = "none" | "read" | "write"

export interface Policy {
  /** The private temp dir sandboxed commands get as TMPDIR. */
  readonly tmp: string
  /** Canonical paths and their access, shallowest first. The deepest rule containing a path decides; any other path is read-only. */
  readonly rules: ReadonlyArray<{ readonly path: string; readonly access: Access }>
}

/** Writes only to the workspace and a fresh temp dir; no reads of credentials or OpenCode's own state, data and config. */
export const policy = (directory: string): Policy => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "opencode-sandbox-")))
  const rules: Array<{ path: string; access: Access }> = [
    ...[".ssh", ".aws", ".gnupg"].map((name) => ({ path: path.join(Global.Path.home, name), access: "none" as const })),
    ...[Global.Path.data, Global.Path.state, Global.Path.config].map((dir) => ({ path: dir, access: "none" as const })),
    // OpenCode saves truncated command and tool output here and tells the agent to read it.
    ...["shell", "tool-output"].map((name) => ({ path: path.join(Global.Path.data, name), access: "read" as const })),
    { path: directory, access: "write" },
    { path: tmp, access: "write" },
  ]
  return {
    tmp,
    rules: rules
      .map((rule) => ({ ...rule, path: canonical(rule.path) ?? rule.path }))
      .toSorted((a, b) => a.path.length - b.path.length),
  }
}

/** What the policy grants on a path. A dangling symlink on the way gets nothing, so it can't redirect a write. */
const access = (policy: Policy, target: string): Access => {
  const real = canonical(target)
  if (real === undefined) return "none"
  return policy.rules.findLast((rule) => FSUtil.contains(rule.path, real))?.access ?? "read"
}

/** Runs every command through the OS sandbox while `current` yields a policy, and refuses to run when it can't. */
export const spawner = (
  inner: ChildProcessSpawner.ChildProcessSpawner["Service"],
  current: Effect.Effect<Policy | undefined>,
) =>
  ChildProcessSpawner.make((command) =>
    Effect.flatMap(current, (policy) =>
      policy ? Effect.flatMap(wrap(command, policy), (wrapped) => inner.spawn(wrapped)) : inner.spawn(command),
    ),
  )

/** Checks every file operation against `current`'s policy before running it. */
export const files = (inner: Files, current: Effect.Effect<Policy | undefined>): Files => {
  const guard = (target: string, need: "read" | "write") =>
    Effect.flatMap(current, (policy) => {
      if (!policy) return Effect.void
      const granted = access(policy, target)
      if (granted === "write" || (need === "read" && granted === "read")) return Effect.void
      return Effect.fail(
        new Failed({
          path: target,
          cause: new Error(`The sandbox does not allow ${need === "read" ? "reading" : "writing"} ${target}`),
        }),
      )
    })
  const realpath = inner.realpath
  const stream = inner.stream
  const writeStream = inner.writeStream
  return {
    read: (target, range) => Effect.andThen(guard(target, "read"), inner.read(target, range)),
    stat: (target) => Effect.andThen(guard(target, "read"), inner.stat(target)),
    list: (target) => Effect.andThen(guard(target, "read"), inner.list(target)),
    realpath: realpath && ((target) => Effect.andThen(guard(target, "read"), realpath(target))),
    stream: stream && ((target, options) => Stream.unwrap(Effect.as(guard(target, "read"), stream(target, options)))),
    write: (target, bytes) => Effect.andThen(guard(target, "write"), inner.write(target, bytes)),
    append: (target, bytes) => Effect.andThen(guard(target, "write"), inner.append(target, bytes)),
    mkdir: (target) => Effect.andThen(guard(target, "write"), inner.mkdir(target)),
    remove: (target) => Effect.andThen(guard(target, "write"), inner.remove(target)),
    move: (from, to) =>
      guard(from, "write").pipe(Effect.andThen(guard(to, "write")), Effect.andThen(inner.move(from, to))),
    writeStream:
      writeStream && ((target, chunks) => Effect.andThen(guard(target, "write"), writeStream(target, chunks))),
  }
}

const wrap = (command: ChildProcess.Command, policy: Policy) => {
  const prefix = launcher(policy)
  if (command._tag !== "StandardCommand" || prefix === undefined)
    return Effect.fail(
      PlatformError.systemError({
        _tag: "PermissionDenied",
        module: "Sandbox",
        method: "spawn",
        description:
          prefix === undefined
            ? `The sandbox is on but can't run here (${process.platform === "linux" ? "install bubblewrap" : `${process.platform} isn't supported yet`}), so the command was not run.`
            : "Piped commands can't run in the sandbox",
      }),
    )
  return Effect.succeed(
    ChildProcess.make(prefix[0], [...prefix.slice(1), command.command, ...command.args], {
      ...command.options,
      env: env(command.options, policy.tmp),
      extendEnv: false,
    }),
  )
}

const launcher = (policy: Policy) => {
  if (process.platform === "darwin" && fs.existsSync("/usr/bin/sandbox-exec"))
    return ["/usr/bin/sandbox-exec", "-p", profile(policy)]
  const bwrap = process.platform === "linux" ? which("bwrap") : null
  if (bwrap) return [bwrap, ...mounts(policy), "--unshare-net", "--unshare-pid", "--die-with-parent", "--"]
  return undefined
}

// Seatbelt applies the last matching rule, so emitting rules shallowest first lets the deepest one win.
const profile = (policy: Policy) =>
  [
    "(version 1)",
    "(allow default)",
    "(deny network*)",
    "(deny file-write*)",
    '(allow file-write* (subpath "/dev"))',
    ...policy.rules.map((rule) => {
      const subpath = `(subpath ${JSON.stringify(rule.path)})`
      if (rule.access === "write") return `(allow file-read* file-write* ${subpath})`
      if (rule.access === "read") return `(allow file-read* ${subpath})\n(deny file-write* ${subpath})`
      return `(deny file-read* file-write* ${subpath})`
    }),
  ].join("\n")

// bwrap mounts in order, so the deepest rule lands on top. Protected paths are masked with an empty tmpfs (directories)
// or /dev/null (files).
const mounts = (policy: Policy) => [
  "--ro-bind",
  "/",
  "/",
  "--dev",
  "/dev",
  "--proc",
  "/proc",
  ...policy.rules.flatMap((rule) => {
    const stat = attempt(() => fs.statSync(rule.path))
    if (!stat) return []
    if (rule.access === "write") return ["--bind", rule.path, rule.path]
    if (rule.access === "read") return ["--ro-bind", rule.path, rule.path]
    return stat.isDirectory() ? ["--tmpfs", rule.path] : ["--ro-bind", "/dev/null", rule.path]
  }),
]

// Sandboxed commands see only these variables, so API keys and tokens in the server's environment stay out.
const env = (options: ChildProcess.CommandOptions, tmp: string) => {
  const source = { ...(options.env === undefined || options.extendEnv ? process.env : {}), ...options.env }
  return {
    ...Object.fromEntries(
      ["PATH", "HOME", "LANG", "TERM"].flatMap((key) => {
        const value = source[key]
        if (value === undefined) return []
        return [[key, Redacted.isRedacted(value) ? Redacted.value(value) : value]]
      }),
    ),
    TMPDIR: tmp,
  }
}

// Resolves symlinks through the nearest existing parent, so a path that doesn't exist yet still lands where a write
// to it would. Undefined when a dangling symlink sits on the way.
const canonical = (target: string): string | undefined => {
  const resolved = path.resolve(target)
  const real = attempt(() => fs.realpathSync.native(resolved))
  if (real !== undefined) return real
  if (attempt(() => fs.lstatSync(resolved))) return undefined
  const parent = path.dirname(resolved)
  if (parent === resolved) return resolved
  const base = canonical(parent)
  return base === undefined ? undefined : path.join(base, path.basename(resolved))
}

const attempt = <A>(run: () => A) => {
  try {
    return run()
  } catch {
    return undefined
  }
}
