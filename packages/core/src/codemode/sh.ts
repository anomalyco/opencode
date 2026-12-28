export * as CodeModeSh from "./sh.js"

import { Extension, Host } from "@opencode/codemode"
import { Effect, Option } from "effect"
import { Environment } from "../environment/index.js"
import { ShellSelect } from "../shell/select.js"

/** Renders a tagged template as a command for `shell`: literal text stays shell syntax, each value becomes quoted arguments. */
export const render = (shell: string, args: ReadonlyArray<unknown>) => {
  const quote = quoter(shell)
  // Raw strings, as in `Bun.$`, so a backslash in the command reaches the shell.
  const literals = rawStrings(args[0])
  return literals.map((literal, index) => (index === 0 ? literal : interpolate(args[index], quote) + literal)).join("")
}

function rawStrings(strings: unknown): ReadonlyArray<string> {
  if (Array.isArray(strings) && "raw" in strings && Array.isArray(strings.raw)) return strings.raw
  throw new TypeError("sh is a template tag: write sh`command ${value}`, not sh(...).")
}

function interpolate(value: unknown, quote: (value: string) => string) {
  return (Array.isArray(value) ? value.flat(Infinity) : [value])
    .filter((item) => item !== undefined && item !== null)
    .map((item) => {
      if (typeof item !== "string" && typeof item !== "number" && typeof item !== "boolean")
        throw new TypeError(
          `sh takes strings, numbers, booleans, and arrays of them, not ${typeof item === "object" ? "an object" : `a ${typeof item}`}.`,
        )
      const text = String(item)
      if (text.includes("\0")) throw new TypeError("sh cannot pass a NUL character in a shell argument.")
      return quote(text)
    })
    .join(" ")
}

function quoter(shell: string) {
  if (ShellSelect.ps(shell)) return powershell
  const name = ShellSelect.name(shell)
  if (name === "cmd") throw new Error("sh tagged template is not supported for cmd.exe")
  if (name === "nu") throw new Error("sh tagged template is not supported for nu")
  if (name === "fish") return fish
  return posix
}

// A leading `=` expands to a command's path in zsh, and `%self` to the shell's process ID in fish.
const POSIX_BAREWORD = /^(?![=%])[A-Za-z0-9_@%+=:,./-]+$/

const posix = (value: string) => (POSIX_BAREWORD.test(value) ? value : `'${value.replaceAll("'", "'\\''")}'`)

// Unlike POSIX shells, fish reads `\\` and `\'` as escapes inside single quotes.
const fish = (value: string) => (POSIX_BAREWORD.test(value) ? value : `'${value.replace(/[\\']/g, "\\$&")}'`)

// A parameter name must stay bare, since a cmdlet takes a quoted one as a value. Words that PowerShell would read as an
// array (`a,b`), a splat (`@a`), a number (`1kb`), or the stop-parsing token (`--%`) are quoted.
const POWERSHELL_BAREWORD = /^(?:--?[A-Za-z][A-Za-z0-9_-]*|[A-Za-z_/][A-Za-z0-9_+=:./-]*|0|[1-9][0-9]*)$/

// PowerShell also ends a single-quoted string at a typographic single quote, so those are doubled too.
const powershell = (value: string) =>
  POWERSHELL_BAREWORD.test(value) ? value : `'${value.replace(/['\u2018-\u201B]/g, "$&$&")}'`

// The shell the shell tool runs a command under in the session's own environment.
const sessionShell = Effect.gen(function* () {
  const environment = yield* Effect.serviceOption(Environment.Service)
  if (Option.isSome(environment) && environment.value.shell !== undefined) return environment.value.shell
  const select = yield* Effect.serviceOption(ShellSelect.Service)
  if (Option.isSome(select)) return yield* select.value.resolve({ priority: "compat" })
  return ShellSelect.resolve({ priority: "compat" })
})

/** The `sh` template tag. It only builds a command string; running it is up to a shell tool. */
export const extension = Extension.make({
  name: "sh",
  globals: {
    // Code Mode drops a program's own functions from arguments, but a host function it was given earlier, such as an
    // uncalled `response.text`, reaches `render` this way and is refused.
    sh: Host.fn(
      (args) =>
        Effect.flatMap(sessionShell, (shell) =>
          Effect.try({ try: () => render(shell, args), catch: (error) => error }),
        ),
      { takesFunctions: true },
    ),
  },
})
