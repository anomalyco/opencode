export * as ShellSelect from "./select.js"

import path from "path"
import { readFile } from "fs/promises"
import { statSync } from "fs"
import { Context, Effect, Layer, Schema } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Bus } from "../bus.js"
import { State } from "../state.js"
import { isAppExecutionAlias, which } from "../util/which.js"

const META: Record<string, { deny?: boolean; login?: boolean; ps?: boolean }> = {
  bash: { login: true },
  dash: { login: true },
  fish: { deny: true, login: true },
  ksh: { login: true },
  nu: { deny: true },
  powershell: { ps: true },
  pwsh: { ps: true },
  sh: { login: true },
  zsh: { login: true },
}

export type Item = {
  path: string
  name: string
  acceptable: boolean
}

export const Options = Schema.Struct({
  gitbash: Schema.optional(Schema.String),
})
export type Options = typeof Options.Type

type Data = {
  shell?: string
}

export type Editor = {
  configure: (shell: string) => void
}

export type ResolveInput = {
  priority: "config" | "compat"
}

export interface Interface extends State.Transformable<Editor> {
  readonly resolve: (input: ResolveInput) => Effect.Effect<string>
  readonly list?: () => Effect.Effect<Item[]>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ShellSelect") {}

export const Event = {
  /** The configured shell changed, so whatever names the shell can refresh. */
  Updated: Bus.ephemeral({ type: "shell-select.updated", schema: {} }),
}

function stat(file: string) {
  return statSync(file, { throwIfNoEntry: false }) ?? undefined
}

function findExecutable(name: string, bin?: string) {
  return which(name, undefined, bin)
}

function full(file: string, options?: Options, bin?: string) {
  if (process.platform !== "win32") return file
  const shell = FSUtil.windowsPath(file)
  if (path.win32.dirname(shell) !== ".") {
    if (shell.startsWith("/") && name(shell) === "bash") return gitbash(options, bin) || shell
    return shell
  }
  if (name(shell) === "bash") return gitbash(options, bin) || findExecutable(shell, bin) || shell
  return findExecutable(shell, bin) || shell
}

function meta(file: string) {
  return META[name(file)]
}

function compatible(file: string) {
  return meta(file)?.deny !== true
}

function rooted(file: string) {
  return path.isAbsolute(FSUtil.windowsPath(file))
}

function executable(file: string, options?: Options, bin?: string) {
  const shell = full(file, options, bin)
  if (rooted(shell)) {
    // Check the alias first: stat throws EACCES for it.
    if (isAppExecutionAlias(shell) || stat(shell)?.isFile()) return shell
    return
  }
  return findExecutable(shell, bin) ?? undefined
}

function win(options?: Options, bin?: string) {
  return Array.from(
    new Set(
      [
        findExecutable("pwsh", bin),
        findExecutable("powershell", bin),
        gitbash(options, bin),
        process.env.COMSPEC || "cmd.exe",
      ]
        .filter((item): item is string => Boolean(item))
        .map((file) => full(file, options, bin)),
    ),
  )
}

async function unix() {
  const text = await readFile("/etc/shells", "utf8").catch(() => "")
  if (text) return Array.from(new Set(text.split("\n").filter((line) => line.trim() && !line.startsWith("#"))))
  return ["/bin/bash", "/bin/zsh", "/bin/sh"]
}

function select(file: string | undefined, options?: Options, opts?: { compatible?: boolean }, bin?: string) {
  if (file && (!opts?.compatible || compatible(file))) {
    const shell = executable(file, options, bin)
    if (shell) return shell
  }
  if (process.platform === "win32") return win(options, bin)[0]
  return fallback(bin)
}

export function gitbash(options?: Options, bin?: string) {
  if (process.platform !== "win32") return
  if (options?.gitbash) return options.gitbash
  const git = findExecutable("git", bin)
  if (!git) return
  const file = path.join(git, "..", "..", "bin", "bash.exe")
  if (stat(file)?.size) return file
}

function fallback(bin?: string) {
  if (process.platform === "darwin") return "/bin/zsh"
  const bash = findExecutable("bash", bin)
  if (bash) return bash
  return "/bin/sh"
}

export function name(file: string) {
  // A Windows machine names its shell the Windows way (`C:\…\pwsh.exe`) whatever this server runs on.
  if (process.platform === "win32" || /^[A-Za-z]:[\\/]|\\|\.exe$/i.test(file))
    return path.win32.parse(FSUtil.windowsPath(file)).name.toLowerCase()
  return path.basename(file).toLowerCase()
}

export function login(file: string) {
  return meta(file)?.login === true
}

export function ps(file: string) {
  return meta(file)?.ps === true
}

function info(file: string, options?: Options, bin?: string): Item {
  const item = full(file, options, bin)
  const n = name(item)
  return {
    path: item,
    name: executable(n, options, bin) ? n : item,
    acceptable: compatible(item),
  }
}

export function args(file: string, command: string) {
  const n = name(file)
  if (n === "cmd") return ["/c", command]
  if (ps(file)) return ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command]
  // zsh aborts the whole line on an unmatched glob; pass it through literally as bash does.
  if (n === "zsh") return ["+o", "nomatch", "-c", command]
  return ["-c", command]
}

const WINDOWS_PATHEXT = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC"

/**
 * Restores the variables Windows needs to resolve bare command names when the server was started without them.
 * PowerShell turns a missing PATHEXT into `.CPL`, so that value counts as missing.
 */
export function windowsEnv(env: Readonly<Record<string, string | undefined>>) {
  const find = (name: string) => Object.keys(env).find((key) => key.toUpperCase() === name)
  const result = { ...env }
  const pathext = find("PATHEXT")
  if (!pathext || !env[pathext] || env[pathext]?.toUpperCase() === ".CPL") result[pathext ?? "PATHEXT"] = WINDOWS_PATHEXT
  const comspec = find("COMSPEC")
  if (!comspec || !env[comspec]) {
    const root = find("SYSTEMROOT")
    result[comspec ?? "COMSPEC"] = path.win32.join((root && env[root]) || "C:\\Windows", "System32", "cmd.exe")
  }
  return result
}

export function environment(bin?: string, filter?: { compatible?: boolean }) {
  return select(process.env.SHELL, undefined, filter, bin)
}

type Cached = {
  readonly bin?: string
  readonly shell?: string
  readonly comspec?: string
  readonly value: string
}

let defaultConfigured: Cached | undefined
let defaultCompatible: Cached | undefined

function exists(file: string, bin?: string) {
  if (rooted(file)) return isAppExecutionAlias(file) || Boolean(stat(file)?.isFile())
  return Boolean(findExecutable(file, bin))
}

// Re-check that the resolved binary still exists so removing a shell drops the cached path without re-probing PATH/git on Windows.
export function resolve(input: ResolveInput, configShell?: string, options?: Options, bin?: string) {
  const filter = input.priority === "compat" ? { compatible: true } : undefined
  if (configShell) return select(configShell, options, filter, bin)
  const shell = process.env.SHELL
  const comspec = process.platform === "win32" ? process.env.COMSPEC : undefined
  if (options?.gitbash) return select(shell, options, filter, bin)
  const cached = input.priority === "compat" ? defaultCompatible : defaultConfigured
  if (cached && cached.bin === bin && cached.shell === shell && cached.comspec === comspec && exists(cached.value, bin))
    return cached.value
  const value = environment(bin, filter)
  if (input.priority === "compat") defaultCompatible = { bin, shell, comspec, value }
  if (input.priority === "config") defaultConfigured = { bin, shell, comspec, value }
  return value
}

export async function list(options?: Options, bin?: string): Promise<Item[]> {
  const shells = process.platform === "win32" ? win(options, bin) : await unix()
  return shells.filter((shell) => executable(shell, options, bin)).map((shell) => info(shell, options, bin))
}

const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const global = yield* Global.Service
      const bus = yield* Bus.Service
      const state = State.create<Data, Editor>({
        name: "shell-select",
        initial: () => ({}),
        notify: State.changes(
          (data) => data.shell ?? null,
          () => bus.publish(Event.Updated, {}).pipe(Effect.asVoid),
        ),
        editor: (editor) => ({
          configure: (shell) => {
            editor.shell = shell
          },
        }),
      })
      return Service.of({
        transform: state.transform,
        reload: state.reload,
        resolve: (input) => Effect.sync(() => resolve(input, state.get().shell, options, global.bin)),
        list: () => Effect.promise(() => list(options, global.bin)),
      })
    }),
  )

export function configured(options?: Options) {
  return makeLocationNode({ service: Service, layer: layer(options), deps: [Global.node, Bus.node] })
}

export const node = configured()
