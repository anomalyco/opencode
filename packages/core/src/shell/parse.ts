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
const ESCALATION_WRAPPERS = new Set(["sudo", "su", "doas"])
const POWERSHELL_LITERAL_FLAG_RE =
  /^-(?:lp|l(?:i(?:t(?:e(?:r(?:a(?:l(?:p(?:a(?:t(?:h)?)?)?)?)?)?)?)?)?)?|psp(?:a(?:t(?:h)?)?)?):?$/i
const POWERSHELL_STACK_FLAG_RE = /^-(?:stack(?:name|nam|na|n)?|st):?$/i

export type Result = {
  commands: Array<{ resource: string; save: string }>
  directories: string[]
}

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
      : ShellScan.scan(command, shellName === "bash" || shellName === "zsh" ? shellName : "posix")
    if (scanned.kind === "opaque") return yield* new OpaqueError({ reason: scanned.reason })

    const output: Result = { commands: [], directories: [] }
    for (const item of scanned.commands) {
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
        const resolved = directoryArgs(directoryCommand, powershell, cwd, shell, home, rules)
        output.directories.push(...resolved.directories)
        if (directoryCommand === parts && resolved.complete) continue
      }
      const decoded = words.map((word, index) => item.words[index] ?? word)
      const selected = prefix(words, decoded)
      // A wrapper whose options cannot be unwrapped saves the exact command rather than any wildcard. The
      // pattern syntax has no escape for `*` or `?`, so a resource containing them saved as the exact
      // command would still match other commands; save nothing instead.
      const conventional =
        selected.length > 0 ? `${selected.join(" ")} *` : /[*?]/.test(item.resource) ? "" : item.resource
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
) {
  const head = command[0]?.text.toLowerCase() ?? ""
  if (head === "popd" || head === "pop-location") return { directories: [], complete: false }

  if (!powershell) {
    let endOfOptions = false
    const operands = command.slice(1).filter((part) => {
      if (endOfOptions) return true
      if (part.text === "--") {
        endOfOptions = true
        return false
      }
      if (part.text === "-") return true
      return !part.text.startsWith("-")
    })
    if (operands.length === 0) return { directories: [], complete: false }
    const resolved = operands.map((part) =>
      part.text === "-"
        ? undefined
        : directoryArgument(part.text, false, cwd, shell, part.unquotedTilde ?? false, home, rules),
    )
    const directories = resolved.filter((item): item is string => item !== undefined)
    return { directories, complete: directories.length === operands.length }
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
        return { directories, complete }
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
  return { directories, complete: sawOperand && complete }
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

const SUDO_SHORT_STANDALONE_RE = /^-[AbEHkKnNPSvV]+$/
const SUDO_SHORT_VALUE_RE = /^-[ugCDRTUhprt]/
const SUDO_LONG_STANDALONE = [
  "--preserve-env",
  "--non-interactive",
  "--set-home",
  "--preserve-groups",
  "--stdin",
  "--askpass",
  "--background",
  "--reset-timestamp",
  "--remove-timestamp",
]
const SUDO_LONG_VALUE = [
  "--user",
  "--group",
  "--chdir",
  "--chroot",
  "--close-from",
  "--other-user",
  "--host",
  "--prompt",
  "--role",
  "--type",
  "--command-timeout",
]

function sudoOptionTokens(token: string): number | undefined {
  if (SUDO_SHORT_STANDALONE_RE.test(token)) return 1
  // An exact short value flag consumes its value from the next token; an attached one like -uroot carries it.
  if (SUDO_SHORT_VALUE_RE.test(token)) return token.length === 2 ? 2 : 1
  if (SUDO_LONG_STANDALONE.some((flag) => token === flag || token.startsWith(`${flag}=`))) return 1
  for (const flag of SUDO_LONG_VALUE) {
    if (token === flag) return 2
    if (token.startsWith(`${flag}=`)) return 1
  }
  return undefined
}

function doasOptionTokens(token: string): number | undefined {
  if (/^-[nS]+$/.test(token)) return 1
  if (/^-[uCa]$/.test(token)) return 2
  if (/^-[uCa]/.test(token)) return 1
  return undefined
}

// Interpreters and command runners execute arbitrary commands, so their own prefix would approve every
// command run through them.
const COMMAND_RUNNERS = new Set([
  // Shells.
  "sh",
  "bash",
  "zsh",
  "ksh",
  "dash",
  "ash",
  "csh",
  "tcsh",
  "fish",
  // Scripting interpreters.
  "python",
  "python2",
  "python3",
  "pypy",
  "pypy3",
  "perl",
  "ruby",
  "raku",
  "php",
  "lua",
  "node",
  "nodejs",
  "deno",
  "bun",
  "npx",
  "bunx",
  "awk",
  "gawk",
  "mawk",
  "nawk",
  "expect",
  "osascript",
  // Remote and container/cluster runners.
  "ssh",
  "scp",
  "sftp",
  "mosh",
  "docker",
  "podman",
  "nerdctl",
  "kubectl",
  // Programs that execute their arguments as a command.
  "env",
  "xargs",
  "find",
  "watch",
  "busybox",
  "nohup",
  "nice",
  "ionice",
  "taskset",
  "time",
  "timeout",
  "setsid",
  "stdbuf",
  "strace",
  "ltrace",
  "chroot",
  "screen",
  "tmux",
  "script",
])

// Path-qualified and version-qualified tokens (`/bin/bash`, `python3.13`) resolve to the same command as
// their bare names, so callers normalize before set membership checks. The trailing slash of
// `/usr/bin/sudo/` would otherwise leave an empty final segment.
function commandBase(token: string): string {
  return (token.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? "").toLowerCase().replace(/\.exe$/, "")
}

function prefix(tokens: string[], names: string[]) {
  const head = names[0] ? commandBase(names[0]) : undefined
  if (head && ESCALATION_WRAPPERS.has(head)) return escalationPrefix(tokens, names, head)
  const plain = tokens[0] ?? ""
  if (tokens.length > 1 && THREE_PAIR.has(`${plain} ${tokens[1]}`)) return tokens.slice(0, 3)
  if (THREE_WORD.has(plain)) return tokens.slice(0, 3)
  return TWO_WORD.has(plain) ? tokens.slice(0, 2) : tokens.slice(0, 1)
}

// Resolves an escalation wrapper's options so the saved pattern covers the wrapped command rather than every
// command run through the wrapper. Returns [] when the wrapper cannot be unwrapped to a concrete inner
// command, which saves the exact command instead of a bare escalation wildcard.
function escalationPrefix(tokens: string[], names: string[], wrapper: string): string[] {
  // `su` takes its command through -c or a login shell, so its arguments never unwrap to an inner command.
  if (wrapper === "su") return []
  let index = 1
  while (index < tokens.length) {
    // Name and option resolution reads the decoded words: quoting is spelling, not structure, so `"-u"`
    // is an option the same way `-u` is. The saved pattern keeps the raw tokens.
    const token = names[index]
    // sudo takes VAR=value environment assignments before the command.
    if (wrapper === "sudo" && /^[A-Za-z_][A-Za-z0-9_]*=/.test(token)) {
      index++
      continue
    }
    if (!token.startsWith("-")) break
    if (token === "--") {
      index++
      break
    }
    const consumed = wrapper === "sudo" ? sudoOptionTokens(token) : doasOptionTokens(token)
    if (consumed === undefined) return []
    index += consumed
  }
  if (index >= tokens.length || names[index].startsWith("-")) return []
  // Path-qualified and version-qualified runners (`/bin/bash`, `python3.13`) run the same wrapped commands
  // as their bare names, so normalize the token before the COMMAND_RUNNERS check.
  const base = commandBase(names[index])
  if (COMMAND_RUNNERS.has(base) || COMMAND_RUNNERS.has(base.replace(/\d+(?:\.\d+)*$/, ""))) return []
  const inner = prefix(tokens.slice(index), names.slice(index))
  if (inner.length === 0) return []
  return [...tokens.slice(0, index), ...inner]
}
