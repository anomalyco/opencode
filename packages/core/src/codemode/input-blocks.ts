export * as CodeModeInputBlocks from "./input-blocks.js"

import { CodeMode } from "@opencode/codemode"

// Lenient about spacing and the tag's quotes, as shell heredocs are: a near miss would otherwise run its text as code.
const OPENER = /^\s*\/\/\s*@input:\s*([A-Za-z_$][\w$]*)\s*<<\s*(['"]?)([A-Za-z_$][\w$]*)\2\s*$/
const COMMENTED_TAG = /^\s*\/\/\s*([A-Za-z_$][\w$]*)[ \t]*$/

export type Parsed =
  | {
      readonly ok: true
      readonly code: string
      /** Absent without blocks, so a program without any sees no `inputs`. */
      readonly inputs: Record<string, string> | undefined
      /** A program line equal to a block's tag: if the program fails to parse, that block may have ended there early. */
      readonly collision: { readonly line: number; readonly opener: number } | undefined
    }
  | { readonly ok: false; readonly error: CodeMode.Diagnostic }

// A slash after one of these starts a regex literal rather than a division.
const REGEX_PREFIX =
  /(?:^|[([{},;=:!&|?+\-*%^~<>]|\b(?:return|typeof|case|in|of|do|else|void|delete|throw|new|await|yield|instanceof))$/
const REGEX_LITERAL = /\/(?:\\.|\[(?:\\.|[^\]\\])*\]|[^/\\[])+\//y

// What the scanner is inside of, innermost last. A "brace" is a block, an object, or a template's `${`.
type Scope = "brace" | "template" | "block-comment" | "if" | "paren"

/**
 * Removes `// @input: <name> <<'TAG'` ... `TAG` blocks from a program and returns their text by name. A block's text runs
 * up to the first line equal to its tag, ignoring trailing spaces or tabs. Blocks may stand anywhere in code, though the
 * description asks for them at the top of `code`; inside a template literal or block comment they stay plain text. Each
 * block is replaced by empty lines, so line numbers in errors still match the source.
 */
export function parse(source: string): Parsed {
  const lines = source.split("\n")
  const inputs = new Map<string, string>()
  const openers: Array<{ readonly tag: string; readonly index: number }> = []
  const program: Array<string> = []
  const scopes: Array<Scope> = []
  let previous = ""
  for (let index = 0; index < lines.length; index++) {
    const match = inCode(scopes) ? OPENER.exec(stripCR(lines[index])) : null
    if (!match) {
      previous = scanLine(lines[index], scopes, previous)
      program.push(lines[index])
      continue
    }
    const name = match[1]
    const tag = match[3]
    if (inputs.has(name)) return { ok: false, error: diagnostic(index + 1, `duplicate input block name "${name}"`) }
    const close = lines.findIndex((line, at) => at > index && trimCloser(line) === tag)
    if (close === -1) {
      const commented = lines.findIndex((line, at) => at > index && COMMENTED_TAG.exec(stripCR(line))?.[1] === tag)
      const hint =
        commented === -1 ? "" : ` (line ${commented + 1} is a comment; close with a line of just ${tag}, not a comment)`
      return { ok: false, error: diagnostic(index + 1, `input block "${name}" has no closing ${tag} line${hint}`) }
    }
    // The last body line's \r belongs to the line break before the closing tag.
    inputs.set(name, stripCR(lines.slice(index + 1, close).join("\n")))
    openers.push({ tag, index })
    program.push(...Array.from({ length: close - index + 1 }, () => ""))
    index = close
  }
  const collision = program
    .flatMap((line, index) => {
      const opener = openers.findLast((item) => item.tag === trimCloser(line) && item.index < index)
      return opener ? [{ line: index + 1, opener: opener.index + 1 }] : []
    })
    .at(0)
  return {
    ok: true,
    code: program.join("\n"),
    inputs: inputs.size > 0 ? Object.fromEntries(inputs) : undefined,
    collision,
  }
}

/** A program's parse failure, with a hint when an input block may have ended early. */
export function explain(parsed: Extract<Parsed, { ok: true }>, error: CodeMode.Diagnostic): CodeMode.Diagnostic {
  if (error.kind !== "ParseError" || !parsed.collision) return error
  // The hint goes after the error's text and before its `    at <program>:line:col` line, when it has one.
  const at = error.message.indexOf("\n    at ")
  const text = at === -1 ? error.message : error.message.slice(0, at)
  return {
    ...error,
    message: `${text}${text.endsWith(".") ? "" : "."} Line ${parsed.collision.line} equals the tag of the input block opened at line ${parsed.collision.opener}; if the block ended early before line ${parsed.collision.line}, pick a tag the text doesn't contain.${at === -1 ? "" : error.message.slice(at)}`,
  }
}

function diagnostic(line: number, message: string): CodeMode.Diagnostic {
  const location = { line, column: 1 }
  return { kind: "ParseError", message: `SyntaxError: ${message}${CodeMode.formatLocation(location)}`, location }
}

function stripCR(line: string) {
  return line.endsWith("\r") ? line.slice(0, -1) : line
}

function trimCloser(line: string) {
  return stripCR(line).replace(/[ \t]+$/, "")
}

function inCode(scopes: ReadonlyArray<Scope>) {
  const scope = scopes.at(-1)
  return scope !== "template" && scope !== "block-comment"
}

// Updates `scopes` past one line, so an opener inside a multi-line template literal or block comment stays plain text.
function scanLine(line: string, scopes: Array<Scope>, previous: string): string {
  let quote: "'" | '"' | undefined
  for (let i = 0; i < line.length; i++) {
    const ch = line[i]
    if (scopes.at(-1) === "block-comment") {
      if (ch === "*" && line[i + 1] === "/") {
        scopes.pop()
        i++
      }
      continue
    }
    if (ch === "\\") {
      i++
      continue
    }
    if (scopes.at(-1) === "template") {
      if (ch === "`") scopes.pop()
      if (ch === "$" && line[i + 1] === "{") {
        scopes.push("brace")
        i++
      }
      continue
    }
    if (quote !== undefined) {
      if (ch === quote) quote = undefined
      continue
    }
    if (ch === "/" && line[i + 1] === "/") return previous
    if (ch === "/" && line[i + 1] === "*") {
      scopes.push("block-comment")
      i++
      continue
    }
    if (/\s/.test(ch)) continue
    // A regex can start the statement after if (...), but a slash after a call can be division.
    const before = previous
    previous = ch
    if (ch === "i" && line[i + 1] === "f" && before !== "." && !/[\w$]/.test(line[i - 1] ?? "")) {
      previous = "if"
      i++
      continue
    }
    if (ch === "(") scopes.push(before === "if" ? "if" : "paren")
    if (ch === ")" && (scopes.at(-1) === "if" || scopes.at(-1) === "paren")) {
      if (scopes.pop() === "if") previous = "condition"
    }
    if (ch === "/" && (before === "condition" || REGEX_PREFIX.test(line.slice(0, i).trimEnd().slice(-11)))) {
      REGEX_LITERAL.lastIndex = i
      if (REGEX_LITERAL.test(line)) i = REGEX_LITERAL.lastIndex - 1
      continue
    }
    if (ch === "'" || ch === '"') {
      quote = ch
      continue
    }
    if (ch === "`") scopes.push("template")
    if (ch === "{") scopes.push("brace")
    if (ch === "}" && scopes.at(-1) === "brace") scopes.pop()
  }
  return previous
}
