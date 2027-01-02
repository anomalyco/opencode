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
type Scope = "brace" | "template" | "block-comment"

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
  for (let index = 0; index < lines.length; index++) {
    const match = inCode(scopes) ? OPENER.exec(stripCR(lines[index])) : null
    if (!match) {
      scanLine(lines[index], scopes)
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

/**
 * A program's parse failure with one hint as its last line, after the engine's location and code frame: that an input
 * block may have ended early, or else that the error's position matches a common mistake: pasted text breaking a
 * template literal or string, half-quoted JSON keys, or TypeScript.
 */
export function explain(parsed: Extract<Parsed, { ok: true }>, error: CodeMode.Diagnostic): CodeMode.Diagnostic {
  if (error.kind !== "ParseError") return error
  const hint = parsed.collision
    ? `Line ${parsed.collision.line} equals the tag of the input block opened at line ${parsed.collision.opener}; if the block ended early before line ${parsed.collision.line}, pick a tag the text doesn't contain.`
    : syntaxHint(parsed.code, error)
  return hint === undefined ? error : { ...error, message: `${error.message}\n${hint}` }
}
const INPUT_BLOCK =
  "put the text in an input block (a `// @input: name <<'END'` line, the text, then a line `END`) and read it as `inputs.name`"

// Each pattern is checked against the code before the error's position and the line from there on.
function syntaxHint(code: string, error: CodeMode.Diagnostic) {
  if (error.location === undefined) return
  const lines = code.split("\n")
  const line = stripCR(lines[error.location.line - 1] ?? "")
  const before = [...lines.slice(0, error.location.line - 1), line.slice(0, error.location.column - 1)].join("\n")
  const rest = line.slice(error.location.column - 1)
  // `{ command": "ls" }` or `{ "command:" "ls" }`: a key half-quoted as JSON.
  if ((/[{,]\s*[\w$]+$/.test(before) && rest.startsWith('":')) || /[{,]\s*"[\w$]+:"\s*$/.test(before))
    return 'Object keys are JavaScript, not JSON: write `{ key: "value" }` with the key unquoted or fully quoted.'
  if (
    (rest.startsWith(":") &&
      /(?:\b(?:const|let|var)\s+[\w$]+|\bfunction\b[^{;]*\)|[(,]\s*[\w$]+\??)\s*$/.test(before)) ||
    (/^as\s+[\w$[{]/.test(rest) && /[\w$)\]]\s+$/.test(before)) ||
    (/^![.)\];,]/.test(rest) && /[\w$)\]]$/.test(before)) ||
    /(?:^|\n)\s*(?:export\s+)?(?:type|interface)\s+$/.test(before)
  )
    return "This is TypeScript syntax; `execute` runs plain JavaScript, so remove type annotations, `as` casts and `!` assertions."
  // A backtick right before the error means one in the text closed the template early.
  if (inTemplate(before) || before.trimEnd().endsWith("`"))
    return `Text inside a template literal has a backtick, \`\${\` or \`\\\` that ended or changed it: ${INPUT_BLOCK}.`
  // A word right after a closing quote: a quote mark in the text ended the string.
  if (
    /^SyntaxError: (?:Unterminated string constant|.*escape sequence)/.test(error.message) ||
    (/["']$/.test(before) && /^[\w$]/.test(rest))
  )
    return `Text inside a quoted string has a line break, its own quote mark or a \`\\\` that ended or changed it: ${INPUT_BLOCK}.`
}

// Whether code ends inside a template literal, skipping quoted strings and comments. Substitutions nested in a template
// aren't tracked, so a backtick inside `${…}` counts as the template's end.
function inTemplate(code: string) {
  let quote: string | undefined
  for (let index = 0; index < code.length; index++) {
    const char = code[index]
    if (quote !== undefined) {
      if (char === "\\") index++
      else if (char === quote || (char === "\n" && quote !== "`")) quote = undefined
      continue
    }
    if (char === "/" && (code[index + 1] === "/" || code[index + 1] === "*")) {
      const end = code.indexOf(code[index + 1] === "/" ? "\n" : "*/", index + 2)
      if (end === -1) return false
      index = end
      continue
    }
    if (char === "'" || char === '"' || char === "`") quote = char
  }
  return quote === "`"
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
  return scope === undefined || scope === "brace"
}

// Updates `scopes` past one line, so an opener inside a multi-line template literal or block comment stays plain text.
function scanLine(line: string, scopes: Array<Scope>) {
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
    if (ch === "/" && line[i + 1] === "/") return
    if (ch === "/" && line[i + 1] === "*") {
      scopes.push("block-comment")
      i++
      continue
    }
    if (ch === "/" && REGEX_PREFIX.test(line.slice(0, i).trimEnd().slice(-11))) {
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
}
