export * as ShellRootDelete from "./root-delete.js"

// cmd /c, ssh and `-c` shells join the words after them into one command line, so a quoting mistake in one word can
// split off an operand nobody wrote, as `cmd /c "rmdir /s /q \"$p\""` does in PowerShell: the string ends at `\"`,
// and rmdir receives `\` (the drive root) before the intended path.
const MAX_DEPTH = 3
const ROOT_RE = /^(?:[\\/]{2}[?.][\\/])?(?:[A-Za-z]:)?[\\/]+(?:\.|\*(?:\.\*)?)?$/
const CMD_PREFIX = new Set(["call", "do", "else"])
const CMD_ATTACHED_RE = /^(rd|rmdir|del|erase)(\/[a-z?].*)$/i
const CMD_FLAGS_RE = /^(?:\/[a-z?])+$/i
const PS_PATH_PARAM_RE =
  /^-(?:l(?:i(?:t(?:e(?:r(?:a(?:l(?:p(?:a(?:t(?:h)?)?)?)?)?)?)?)?)?)?|lp|p(?:a(?:t(?:h)?)?)?|psp(?:a(?:t(?:h)?)?)?):/i

/**
 * The operand that makes `words` recursively delete a whole drive (`\`, `/`, `C:\`, also with `*`, `.` or `\\?\`),
 * looking through commands run by cmd /c, ssh, PowerShell -Command and `-c` shells. Undefined when there is none.
 */
export function find(words: readonly string[], depth = 0): string | undefined {
  const unwrapped = unwrapCmd(words)
  const head = (unwrapped[0] ?? "").replace(/^@+/, "")
  const attached = CMD_ATTACHED_RE.exec(head)
  const name = attached ? attached[1].toLowerCase() : program(head)
  const args = attached ? [attached[2], ...unwrapped.slice(1)] : unwrapped.slice(1)
  const inner = nested(name, args)
  if (inner !== undefined)
    return depth < MAX_DEPTH
      ? commands(inner)
          .map((command) => find(command, depth + 1))
          .find((operand) => operand !== undefined)
      : undefined
  return operands(name, args)?.find((operand) => ROOT_RE.test(operand))
}

function program(word: string) {
  return (word.split(/[\\/]/).pop() ?? "").toLowerCase().replace(/\.exe$/, "")
}

// Drops leading cmd.exe prefixes (`@`, `call`, `else`, `do`, and `if [/i] [not] <condition>`) before the real command.
function unwrapCmd(words: readonly string[]): readonly string[] {
  const head = (words[0] ?? "").replace(/^@+/, "").toLowerCase()
  if (CMD_PREFIX.has(head)) return unwrapCmd(words.slice(1))
  if (head !== "if") return words
  const afterFlag = /^\/i$/i.test(words[1] ?? "") ? 2 : 1
  const cond = /^not$/i.test(words[afterFlag] ?? "") ? afterFlag + 1 : afterFlag
  const keyword = (words[cond] ?? "").toLowerCase()
  if (keyword === "exist" || keyword === "errorlevel" || keyword === "defined") return unwrapCmd(words.slice(cond + 2))
  if ((words[cond] ?? "").includes("==")) return unwrapCmd(words.slice(cond + 1))
  if (/^(?:equ|neq|lss|leq|gtr|geq)$/i.test(words[cond + 1] ?? "")) return unwrapCmd(words.slice(cond + 3))
  return words
}

// The command line a wrapper runs, joined the way the wrapper joins it.
function nested(name: string, args: readonly string[]) {
  if (name === "cmd") {
    const index = args.findIndex((arg) => /^\/[ck]/i.test(arg))
    if (index < 0) return undefined
    const inline = args[index].slice(2)
    return [inline, ...args.slice(index + 1)].filter(Boolean).join(" ")
  }
  if (name === "powershell" || name === "pwsh") {
    const index = args.findIndex((arg) => /^-(?:c|command)$/i.test(arg))
    return index < 0 ? undefined : args.slice(index + 1).join(" ")
  }
  if (name === "bash" || name === "sh" || name === "zsh" || name === "dash") {
    const index = args.findIndex((arg) => /^-[a-z]*c[a-z]*$/.test(arg))
    return index < 0 ? undefined : args[index + 1]
  }
  if (name === "ssh") {
    // Options of OpenSSH's ssh that take a value; the first other word is the host, and the rest the remote command.
    const host = args.findIndex(
      (arg, index) => !arg.startsWith("-") && !/^-[BbcDEeFIiJLlmOopQRSWw]$/.test(args[index - 1] ?? ""),
    )
    return host < 0 || host === args.length - 1 ? undefined : args.slice(host + 1).join(" ")
  }
  return undefined
}

// What a recursive delete removes; undefined when the command is not one.
function operands(name: string, args: readonly string[]) {
  const recurse = (arg: string) => /^-r(?:e(?:c(?:u(?:r(?:s(?:e)?)?)?)?)?)?(?::\$true)?$/i.test(arg)
  const cmdFlag = (arg: string) => /^\/[a-z?]/i.test(arg)
  const expanded = args.map((arg) => arg.replace(PS_PATH_PARAM_RE, ""))
  if (name === "rd" || name === "rmdir" || name === "del" || name === "erase") {
    const parts = expanded.flatMap((arg) => (CMD_FLAGS_RE.test(arg) ? arg.split(/(?=\/)/) : [arg]))
    return parts.some((arg) => /^\/s$/i.test(arg) || recurse(arg))
      ? parts.filter((arg) => !cmdFlag(arg) && !arg.startsWith("-"))
      : undefined
  }
  if (name === "rm")
    return expanded.some((arg) => arg === "--recursive" || /^-[a-zA-Z]*[rR][a-zA-Z]*$/.test(arg) || recurse(arg))
      ? positional(expanded)
      : undefined
  if (name === "remove-item" || name === "ri") return expanded.some(recurse) ? positional(expanded) : undefined
  // Mirroring or purging into a drive deletes everything on it that the source lacks.
  if (name === "robocopy")
    return args.some((arg) => /^\/(?:mir|purge)$/i.test(arg))
      ? args.filter((arg) => !cmdFlag(arg)).slice(1, 2)
      : undefined
  return undefined
}

function positional(args: readonly string[]) {
  const end = args.indexOf("--")
  return end < 0
    ? args.filter((arg) => !arg.startsWith("-"))
    : [...args.slice(0, end).filter((arg) => !arg.startsWith("-")), ...args.slice(end + 1)]
}

// Splits a joined command line into the words of each command, at unquoted `&`, `|`, `;`, parens and newlines.
function commands(line: string) {
  const result: string[][] = [[]]
  let word: string | undefined
  let quote: string | undefined
  const end = () => {
    if (word !== undefined) result[result.length - 1].push(word)
    word = undefined
  }
  for (const char of line) {
    if (quote) {
      if (char === quote) quote = undefined
      else word += char
      continue
    }
    if (char === '"' || char === "'") {
      quote = char
      word ??= ""
      continue
    }
    if (/\s/.test(char) && char !== "\n") {
      end()
      continue
    }
    if (/[&|;()\n]/.test(char)) {
      end()
      if (result[result.length - 1].length > 0) result.push([])
      continue
    }
    word = (word ?? "") + char
  }
  end()
  return result.filter((command) => command.length > 0)
}
