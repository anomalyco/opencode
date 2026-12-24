export * as ShellParse from "./parse.js"

import { Effect, Result, Schema } from "effect"
import fs from "fs"
import os from "os"
import path from "path"
import { ShellScan } from "./scan.js"
import { ShellSelect } from "./select.js"
import { Wildcard } from "../util/wildcard.js"

type Part = { type: string; text: string; raw: string; unquotedTilde?: boolean }
const CWD = new Set(["cd", "chdir", "popd", "pushd", "push-location", "set-location"])
const POWERSHELL_LITERAL_FLAG_RE =
  /^-(?:lp|l(?:i(?:t(?:e(?:r(?:a(?:l(?:p(?:a(?:t(?:h)?)?)?)?)?)?)?)?)?)?|psp(?:a(?:t(?:h)?)?)?):?$/i
const POWERSHELL_STACK_FLAG_RE = /^-(?:stack(?:name|nam|na|n)?|st):?$/i

export type Result = {
  commands: Array<{ resource: string; save: string }>
  directories: string[]
}

type DirectoryScope = { stack: string[]; previous?: string }
type DirectoryResolution = { directories: string[]; targets: Array<string | undefined>; complete: boolean }

export class OpaqueError extends Schema.TaggedError<OpaqueError>()("ShellParse.OpaqueError", {
  reason: Schema.String,
}) {
  override get message() {
    return `Portable shell scanner cannot analyze command: ${this.reason}`
  }
}

// A permission prefix names what a command does, so `docker ps -a` approves `docker ps` rather than all of `docker`.
// These are the programs whose prefix is longer than the program itself; anything else keeps one word. Programs not
// listed here need no entry: one word is the default.
const TWO_WORD = new Set([
  "bazel",
  "brew",
  "bun",
  "cargo",
  "cdk",
  "cf",
  "cmake",
  "composer",
  "consul",
  "crictl",
  "deno",
  "docker",
  "eksctl",
  "firebase",
  "flyctl",
  "git",
  "go",
  "gradle",
  "helm",
  "heroku",
  "hugo",
  "ip",
  "kind",
  "kubectl",
  "kustomize",
  "make",
  "mc",
  "minikube",
  "mongosh",
  "mysql",
  "mvn",
  "ng",
  "npm",
  "npx",
  "nvm",
  "nx",
  "openssl",
  "pip",
  "pipenv",
  "pnpm",
  "poetry",
  "podman",
  "psql",
  "pulumi",
  "python",
  "pyenv",
  "rake",
  "rbenv",
  "redis-cli",
  "rustup",
  "serverless",
  "skaffold",
  "sls",
  "sst",
  "swift",
  "systemctl",
  "terraform",
  "tmux",
  "turbo",
  "ufw",
  "vault",
  "vercel",
  "volta",
  "wp",
  "yarn",
])
// Programs whose subcommand runs two words deep: `gcloud compute instances …`.
const THREE_WORD = new Set(["aws", "az", "doctl", "gcloud", "gh", "sfdx"])
// Programs whose subcommand stays with the program: `kubectl rollout restart …`.
const THREE_PAIR = new Set([
  "bun run",
  "bun x",
  "cargo add",
  "cargo run",
  "consul kv",
  "deno task",
  "docker builder",
  "docker compose",
  "docker container",
  "docker image",
  "docker network",
  "docker volume",
  "eksctl create",
  "git config",
  "git remote",
  "git stash",
  "ip addr",
  "ip link",
  "ip netns",
  "ip route",
  "kind create",
  "kubectl kustomize",
  "kubectl rollout",
  "mc admin",
  "npm exec",
  "npm init",
  "npm run",
  "npm view",
  "opencode api",
  "openssl req",
  "openssl x509",
  "pnpm dlx",
  "pnpm exec",
  "pnpm run",
  "podman container",
  "podman image",
  "pulumi stack",
  "terraform workspace",
  "vault auth",
  "vault kv",
  "yarn dlx",
  "yarn run",
])

export function scan(
  command: string,
  shell: string,
  cwd: string,
  options: { readonly home?: string | null; readonly path?: path.PlatformPath } = {},
): Effect.Effect<Result, OpaqueError> {
  // A non-local environment's home is not this server's, so `~` there is left as written for locating to resolve there.
  const home = options.home === null ? undefined : (options.home ?? os.homedir())
  const rules = options.path ?? path
  return Effect.gen(function* () {
    const powershell = ShellSelect.ps(shell)
    const shellName = ShellSelect.name(shell)
    const scanned = powershell
      ? ShellScan.scanPowerShell(command)
      : ShellScan.scan(command, shellName === "bash" || shellName === "zsh" ? shellName : "posix", {
          trackDirectories: true,
        })
    if (scanned.kind === "opaque") return yield* new OpaqueError({ reason: scanned.reason })

    const output: Result = { commands: [], directories: [] }
    const scopes = new Map<number, DirectoryScope>([[0, { stack: [cwd] }]])
    const scopeFor = (item: (typeof scanned.commands)[number]) => {
      const directory = item.directory
      if (!directory) return scopes.get(0)!
      const existing = scopes.get(directory.id)
      if (existing) return existing
      const parent = scopes.get(directory.parent) ?? scopes.get(0)!
      const state = { stack: [...parent.stack], previous: parent.previous }
      scopes.set(directory.id, state)
      return state
    }
    for (const item of scanned.commands) {
      const scope = powershell ? undefined : scopeFor(item)
      // Declarations are skipped as standalone permission resources, while nested substitutions remain.
      if (item.declaration) continue
      if (item.redirectPrefixEnd !== undefined) {
        const head = item.resource.slice(0, item.redirectPrefixEnd)
        const next = item.resource[item.redirectPrefixEnd]
        const separator = next === "\t" || next === "\n" ? next : " "
        output.commands.push({ resource: item.resource, save: `${head}${separator}*` })
        continue
      }
      const words =
        item.redirectWordCount === undefined ? item.rawWords : item.rawWords.slice(0, item.redirectWordCount)
      // Bare statement-head foreach blocks act as PowerShell control flow rather than cmdlet invocations.
      if (
        powershell &&
        item.statementHead &&
        /^foreach(?:-|$)/i.test(words[0] ?? "") &&
        words.length > 1 &&
        words.slice(1).every((word) => word.startsWith("{"))
      )
        continue
      const parts = powershell
        ? words.flatMap((raw, index): Part[] => {
            const text =
              !raw.includes("`$") && /['"`]/.test(raw) ? (item.words[index] ?? raw) : raw.replaceAll("`$", "\0")
            if (!/^-[A-Za-z_?][\w?-]*(?::|$)/.test(raw)) return [{ type: "word", text, raw }]
            const colon = text.indexOf(":")
            if (colon >= 0) {
              const rawColon = raw.indexOf(":")
              return colon + 1 < text.length
                ? [
                    { type: "command_parameter", text: text.slice(0, colon), raw: raw.slice(0, rawColon) },
                    { type: "word", text: text.slice(colon + 1), raw: rawColon >= 0 ? raw.slice(rawColon + 1) : raw },
                  ]
                : [{ type: "command_parameter", text: text.slice(0, colon), raw }]
            }
            return [{ type: "command_parameter", text, raw }]
          })
        : item.rawWords.map((raw, index): Part => {
            const word = item.words[index] ?? raw
            return {
              type: "word",
              text: isStaticBashWord(raw) ? word.replaceAll("$", "\0") : "$",
              raw,
              unquotedTilde: raw.startsWith("~"),
            }
          })
      const directoryCommand = unwrapDirectoryCommand(powershell ? words : item.rawWords, parts, powershell)
      if (directoryCommand) {
        const running = scope?.stack[0] ?? cwd
        const resolved = directoryArgs(directoryCommand, powershell, running, shell, home, rules)
        if (powershell) {
          output.directories.push(...resolved.directories)
        } else {
          for (const [index, directory] of resolved.directories.entries()) {
            const target = resolved.targets[index]
            output.directories.push(
              target === undefined || rules.resolve(cwd, directory) === target
                ? directory
                : rules.relative(cwd, target) || ".",
            )
          }
          if (scope && item.directory?.update !== false) advanceDirectory(scope, directoryCommand, resolved)
        }
        if (directoryCommand === parts && resolved.complete) continue
      }
      const selected = prefix(words)
      const conventional = `${selected.join(" ")} *`
      const end = item.wordEnds?.[selected.length - 1]
      // Keep existing grants stable unless normalized spacing loses the original source boundary.
      const save =
        !powershell || end === undefined || Wildcard.match(item.resource, conventional)
          ? conventional
          : item.resource[end] === "("
            ? `${item.resource.slice(0, end)}(*`
            : (() => {
                const boundary =
                  item.wordEnds?.find(
                    (value) => value >= end && (value >= item.resource.length || /\s/.test(item.resource[value])),
                  ) ?? end
                const separator = /^\s+(?:`(?:\r\n|\r|\n)\s*)?/.exec(item.resource.slice(boundary))?.[0]
                return `${item.resource.slice(0, boundary)}${separator ?? " "}*`
              })()
      output.commands.push({
        resource: item.resource,
        save,
      })
    }
    return output
  })
}

function unwrapDirectoryCommand(rawWords: string[], parts: Part[], powershell: boolean) {
  const head = powershell ? rawWords[0]?.toLowerCase() : rawWords[0]
  if (CWD.has(head ?? "")) return parts
  if (powershell) return
  let index = 0
  while (rawWords[index] === "builtin" || rawWords[index] === "command") {
    const wrapper = rawWords[index]
    index++
    while (rawWords[index]?.startsWith("-")) {
      const flag = rawWords[index]
      index++
      if (flag === "--") break
      if (wrapper === "command" && /^-[p]*[vV]/.test(flag)) return
    }
  }
  return index > 0 && CWD.has(rawWords[index] ?? "") ? parts.slice(index) : undefined
}

function isStaticBashWord(raw: string) {
  let quote: "'" | '"' | "$'" | undefined
  let segmentStarted = false
  let segmentLeadingDot = false
  let segmentGlob = false
  let hasAnsiEscape = false
  let hasUnquotedGlob = false
  const braces: boolean[] = []
  const recordChar = (char: string, unquotedGlob = false) => {
    if (unquotedGlob) hasUnquotedGlob = true
    if (hasAnsiEscape && hasUnquotedGlob) return false
    if (char === "/") {
      segmentStarted = false
      segmentLeadingDot = false
      segmentGlob = false
      return true
    }
    if (!segmentStarted) {
      segmentStarted = true
      segmentLeadingDot = char === "."
    }
    if (unquotedGlob) segmentGlob = true
    return !(segmentLeadingDot && segmentGlob)
  }

  for (let index = 0; index < raw.length; index++) {
    const char = raw[index]
    const next = raw[index + 1] ?? ""
    if (quote === "'") {
      if (char === "'") {
        quote = undefined
        continue
      }
      if (!recordChar(char)) return false
      continue
    }
    if (quote === "$'") {
      if (char === "\\") {
        hasAnsiEscape = true
        if (hasUnquotedGlob) return false
        index++
        continue
      }
      if (char === "'") {
        quote = undefined
        continue
      }
      if (!recordChar(char)) return false
      continue
    }
    if (quote === '"') {
      if (char === "\\" && '$`"\\\n'.includes(next)) {
        index++
        if (next !== "\n" && !recordChar(next)) return false
        continue
      }
      if (char === '"') {
        quote = undefined
        continue
      }
      if (char === "`" || (char === "$" && (/[A-Za-z_0-9@*#?$!({[-]/.test(next) || raw.startsWith("\\\n", index + 1))))
        return false
      if (!recordChar(char)) return false
      continue
    }
    if (char === "\\") {
      index++
      if (next !== "\n" && !recordChar(next)) return false
      continue
    }
    if (char === "'") {
      quote = "'"
      continue
    }
    if (char === '"') {
      quote = '"'
      continue
    }
    if (char === "$" && next === "'") {
      quote = "$'"
      index++
      continue
    }
    if (char === "$" && next === '"') {
      quote = '"'
      index++
      continue
    }
    if (
      char === "`" ||
      ((char === "<" || char === ">" || char === "=") && next === "(") ||
      (char === "$" && (/[A-Za-z_0-9@*#?$!({[-]/.test(next) || raw.startsWith("\\\n", index + 1)))
    )
      return false
    if (char === "{") {
      braces.push(false)
      if (!recordChar(char)) return false
      continue
    }
    if (braces.length > 0 && (char === "," || (char === "." && next === "."))) {
      braces[braces.length - 1] = true
    }
    if (char === "}" && braces.length > 0) {
      if (braces.pop()) return false
      if (!recordChar(char)) return false
      continue
    }
    if (!recordChar(char, char === "*" || char === "?" || char === "[")) return false
  }
  return quote === undefined
}

function hasPowerShellDotWildcard(raw: string) {
  let quote: "'" | '"' | undefined
  let segmentStarted = false
  let segmentLeadingDot = false
  let segmentGlob = false
  let hasQuoteEscape = false
  let hasUnquotedGlob = false
  const recordChar = (char: string, unquotedGlob = false) => {
    if (unquotedGlob) hasUnquotedGlob = true
    if (hasQuoteEscape && hasUnquotedGlob) return true
    if (char === "/" || char === "\\") {
      segmentStarted = false
      segmentLeadingDot = false
      segmentGlob = false
      return false
    }
    if (!segmentStarted) {
      segmentStarted = true
      segmentLeadingDot = char === "."
    }
    if (unquotedGlob) segmentGlob = true
    return segmentLeadingDot && segmentGlob
  }

  for (let index = 0; index < raw.length; index++) {
    const char = raw[index]
    const next = raw[index + 1] ?? ""
    if (quote === "'") {
      if (char === "'" && next === "'") {
        index++
        if (recordChar("'")) return true
        continue
      }
      if (char === "'") {
        quote = undefined
        continue
      }
      if (recordChar(char)) return true
      continue
    }
    if (quote === '"') {
      if (char === "`") {
        hasQuoteEscape = true
        if (hasUnquotedGlob) return true
        index++
        continue
      }
      if (char === '"' && next === '"') {
        index++
        if (recordChar('"')) return true
        continue
      }
      if (char === '"') {
        quote = undefined
        continue
      }
      if (recordChar(char)) return true
      continue
    }
    if (char === "`") {
      index++
      if (recordChar(next)) return true
      continue
    }
    if (char === "'" || char === '"') {
      quote = char
      continue
    }
    if (recordChar(char, char === "*" || char === "?" || char === "[")) return true
  }
  return false
}

function directoryArgs(
  command: Part[],
  powershell: boolean,
  cwd: string,
  shell: string,
  home: string | undefined,
  rules: path.PlatformPath,
): DirectoryResolution {
  const head = command[0]?.text.toLowerCase() ?? ""
  if (head === "popd" || head === "pop-location") return { directories: [], targets: [], complete: false }

  if (!powershell) {
    const zsh = ShellSelect.name(shell) === "zsh"
    const pushd = head === "pushd"
    let endOfOptions = false
    const resolved = command.slice(1).flatMap((part) => {
      if (!endOfOptions && part.text === "--") {
        endOfOptions = true
        return []
      }
      // `-` selects `$OLDPWD` in every POSIX shell, even after `--`.
      if (part.text === "-") return [undefined]
      // zsh treats only an exact `+N` or `-N` as a stack selection, and still does after `--`;
      // other `+`-prefixed operands are literal paths that need directory permission checks.
      if (zsh && /^[+-]\d+$/.test(part.text)) return [undefined]
      if (!endOfOptions) {
        // bash `pushd` reads `+` operands with `strtoimax` (so `++1`, `'+1 '` and `'+ 1'` rotate too)
        // and only `-n` is a flag; other `-`-prefixed operands (e.g. `-0`) also rotate the stack.
        if (pushd && !zsh && (part.text.startsWith("+") || (part.text.startsWith("-") && part.text !== "-n")))
          return [undefined]
        if (part.text.startsWith("-")) return []
      }
      const directory = directoryArgument(part.text, false, cwd, shell, part.unquotedTilde ?? false, home, rules)
      if (directory === undefined) return [undefined]
      const target =
        (part.unquotedTilde ?? false) && directory.startsWith("~") ? undefined : rules.resolve(cwd, directory)
      return [{ directory, target }]
    })
    if (resolved.length === 0) return { directories: [], targets: [], complete: false }
    const entries = resolved.filter(
      (item): item is { directory: string; target: string | undefined } => item !== undefined,
    )
    return {
      directories: entries.map((item) => item.directory),
      targets: entries.map((item) => item.target),
      complete: entries.length === resolved.length,
    }
  }

  const directories: string[] = []
  let pathFlag = false
  let literalFlag = false
  let endOfParameters = false
  let sawOperand = false
  let complete = true
  for (const part of command.slice(1)) {
    if (!endOfParameters && part.text === "--") {
      endOfParameters = true
      continue
    }
    if (pathFlag) {
      sawOperand = true
      const value =
        !literalFlag && (hasPowerShellDotWildcard(part.raw) || part.text === "-" || part.text === "+")
          ? undefined
          : directoryArgument(part.text, true, cwd, shell, false, home, rules)
      if (value) directories.push(value)
      if (!value) complete = false
      pathFlag = false
      literalFlag = false
      continue
    }
    if (!endOfParameters && part.type === "command_parameter") {
      if (POWERSHELL_STACK_FLAG_RE.test(part.text)) {
        complete = false
        return { directories, targets: [], complete }
      }
      literalFlag = POWERSHELL_LITERAL_FLAG_RE.test(part.text)
      pathFlag = literalFlag || /^-p(?:ath|at|a)?:?$/i.test(part.text)
      continue
    }
    sawOperand = true
    const value =
      hasPowerShellDotWildcard(part.raw) || (!endOfParameters && (part.raw === "-" || part.raw === "+"))
        ? undefined
        : directoryArgument(part.text, true, cwd, shell, false, home, rules)
    if (value) directories.push(value)
    if (!value) complete = false
  }
  return { directories, targets: [], complete: sawOperand && complete }
}

function posixDirectoryOperands(command: Part[]) {
  let endOfOptions = false
  return command.slice(1).filter((part) => {
    if (endOfOptions) return true
    if (part.text === "--") {
      endOfOptions = true
      return false
    }
    if (part.text === "-") return true
    return !part.text.startsWith("-")
  })
}

function setCurrent(scope: DirectoryScope, target: string) {
  const current = scope.stack[0]
  scope.stack[0] = target
  if (current !== undefined) scope.previous = current
}

function advanceDirectory(scope: DirectoryScope, command: Part[], resolved: DirectoryResolution) {
  const head = command[0]?.text.toLowerCase() ?? ""
  const args = command.slice(1).map((part) => part.text)
  if (head === "popd") {
    const index = popdIndex(args, scope.stack.length)
    if (index !== undefined && index < scope.stack.length && scope.stack.length > 1) {
      const current = scope.stack[0]
      scope.stack.splice(index, 1)
      if (index === 0 && current !== undefined) scope.previous = current
    }
    return
  }
  if (head === "pushd" && resolved.targets.length === 0) {
    if (args.length === 0 && scope.stack.length >= 2) {
      const current = scope.stack[0]!
      setCurrent(scope, scope.stack[1]!)
      scope.stack[1] = current
    }
    return
  }
  if (head !== "cd" && head !== "chdir" && head !== "pushd") return
  const operands = posixDirectoryOperands(command)
  if ((head === "cd" || head === "chdir") && operands.length === 1) {
    const operand = operands[0]!
    const previous = operand.text === "-" || ((operand.unquotedTilde ?? false) && operand.text === "~-")
    if (previous) {
      if (scope.previous === undefined) return
      const current = scope.stack[0]
      scope.stack[0] = scope.previous
      scope.previous = current
      return
    }
  }
  if (!resolved.complete || resolved.targets.length !== 1) return
  const target = resolved.targets[0]
  if (target === undefined) return
  if (head === "pushd") {
    if (args.includes("-n")) scope.stack.splice(Math.min(1, scope.stack.length), 0, target)
    else scope.stack.unshift(target)
    return
  }
  setCurrent(scope, target)
}

function popdIndex(args: string[], length: number) {
  let index = 0
  let suppress = false
  for (const arg of args) {
    if (arg === "--") continue
    if (arg === "-n") {
      suppress = true
      continue
    }
    const match = /^([+-])(\d+)$/.exec(arg)
    if (!match) continue
    const value = Number(match[2])
    index = match[1] === "+" ? value : length - 1 - value
  }
  return suppress ? undefined : index
}

function directoryArgument(
  value: string,
  powershell: boolean,
  cwd: string,
  shell: string,
  unquotedTilde: boolean,
  home: string | undefined,
  rules: path.PlatformPath,
) {
  if (!powershell) return expandKnownDirectory(value, false, cwd, unquotedTilde, home, rules)
  const quote = value[0]
  const text = (quote === '"' || quote === "'") && value.at(-1) === quote ? value.slice(1, -1) : value

  // PowerShell exposes environment variables through $env:NAME and provides these
  // automatic directory variables. Expand only values we can determine without executing code: on a non-local
  // environment, whose variables this server does not know, only $PWD. What is left unexpanded keeps its `$` and stays unresolved.
  if (home === undefined)
    return expandKnownDirectory(
      text.replace(/\$(?:\{PWD\}|PWD(?=$|[\\/]))/gi, () => cwd),
      true,
      cwd,
      false,
      home,
      rules,
    )
  return expandKnownDirectory(
    text
      .replace(/\$\{env:([^}]+)\}/gi, (_, key: string) => environment(key) ?? "")
      .replace(/\$env:([A-Za-z_][A-Za-z0-9_]*)/gi, (_, key: string) => environment(key) ?? "")
      .replace(/\$(?:\{(HOME|PWD|PSHOME)\}|(HOME|PWD|PSHOME)(?=$|[\\/]))/gi, (_, braced?: string, bare?: string) => {
        const key = (braced ?? bare ?? "").toUpperCase()
        if (key === "HOME") return home
        if (key === "PWD") return cwd
        return rules.dirname(shell)
      }),
    true,
    cwd,
    false,
    home,
    rules,
  )
}

function expandKnownDirectory(
  value: string,
  powershell: boolean,
  cwd: string,
  unquotedTilde: boolean,
  home: string | undefined,
  rules: path.PlatformPath,
) {
  // Unknown shell expressions cannot be resolved safely during permission analysis.
  if (value.includes("$") || value.includes("`") || (powershell && value.startsWith("("))) return
  const resolved = value.replaceAll("\0", "$")
  const windows = rules === path.win32
  if (resolved.startsWith("~")) {
    // A non-local environment's home is not this server's: leave `~` as written so locating resolves it there. A quoted
    // or escaped `~` is a directory of that name to `sh`, and `./` keeps locating from reading it as a home.
    // PowerShell words carry no such flag and stay as written.
    if (home === undefined) return unquotedTilde || powershell ? resolved : `./${resolved}`
    if (resolved === "~") return home
    if (resolved.startsWith("~/") || (windows && resolved.startsWith("~\\"))) return rules.join(home, resolved.slice(2))
  }
  if (unquotedTilde && !windows) {
    if (resolved === "~+") return cwd
    if (resolved.startsWith("~+/")) return rules.join(cwd, resolved.slice(3))
    if (/^~(?:[-+](?:\d+)?|\d+)(?=$|\/)/.test(resolved)) return
    const userMatch = /^~([A-Za-z_][A-Za-z0-9._-]*)(?=$|\/)/.exec(resolved)
    if (userMatch) {
      const user = userMatch[1]
      const userHome = resolveUserHome(user)
      if (!userHome) return
      return rules.join(userHome, resolved.slice(user.length + 1))
    }
  }
  return resolved
}

let cachedPasswdHomes: ReadonlyMap<string, string> | undefined

function passwdHomes() {
  if (cachedPasswdHomes) return cachedPasswdHomes
  const content = Result.try(() => fs.readFileSync("/etc/passwd", "utf8"))
  const entries = Result.isSuccess(content)
    ? content.success.split("\n").flatMap((line): Array<[string, string]> => {
        if (!line || line.startsWith("#")) return []
        const fields = line.split(":")
        const name = fields[0]
        const home = fields[5]
        return name && home ? [[name, home]] : []
      })
    : []
  cachedPasswdHomes = new Map(entries)
  return cachedPasswdHomes
}

function resolveUserHome(user: string) {
  const current = Result.try(() => os.userInfo())
  if (Result.isSuccess(current) && current.success.username === user && current.success.homedir) {
    return current.success.homedir
  }
  const fromPasswd = passwdHomes().get(user)
  if (fromPasswd) return fromPasswd
  if (process.platform === "darwin") {
    const candidate = path.join("/Users", user)
    const exists = Result.try(() => fs.statSync(candidate).isDirectory())
    if (Result.isSuccess(exists) && exists.success) return candidate
  }
}

function environment(key: string) {
  if (process.platform !== "win32") return process.env[key]
  const name = Object.keys(process.env).find((item) => item.toLowerCase() === key.toLowerCase())
  return name ? process.env[name] : undefined
}

function prefix(tokens: string[]) {
  const head = tokens[0] ?? ""
  if (tokens.length > 1 && THREE_PAIR.has(`${head} ${tokens[1]}`)) return tokens.slice(0, 3)
  if (THREE_WORD.has(head)) return tokens.slice(0, 3)
  return TWO_WORD.has(head) ? tokens.slice(0, 2) : tokens.slice(0, 1)
}
