export * as CodeModeNameHints from "./name-hints.js"

import { CodeMode } from "@opencode/codemode"

// Node and browser globals the runtime doesn't have, which scripts reach for out of habit.
const MISSING = new Set([
  "process",
  "module",
  "exports",
  "__dirname",
  "__filename",
  "setTimeout",
  "setInterval",
  "clearTimeout",
  "clearInterval",
  "setImmediate",
  "queueMicrotask",
  "performance",
  "WebAssembly",
  "AbortSignal",
  "AbortController",
  "Intl",
  "window",
  "document",
  "navigator",
  "localStorage",
  "Deno",
  "Worker",
  "eval",
  "Proxy",
  "Reflect",
  "WeakRef",
  "Int8Array",
  "Int16Array",
  "Int32Array",
  "Uint16Array",
  "Uint32Array",
  "Float32Array",
  "Float64Array",
  "BigInt64Array",
])

/**
 * An unknown-identifier or host-global failure with one line naming its likely cause. `code` is the program the error
 * came from, `inputs` whether it had input blocks, and `repl` whether it ran as a REPL cell.
 */
export function explain(
  error: CodeMode.Diagnostic,
  program: { readonly code: string; readonly inputs: boolean; readonly repl: boolean },
): CodeMode.Diagnostic {
  const hint = hintFor(error, program)
  return hint === undefined ? error : { ...error, message: `${error.message}\n${hint}` }
}

function hintFor(
  error: CodeMode.Diagnostic,
  program: { readonly code: string; readonly inputs: boolean; readonly repl: boolean },
) {
  const global = /^Cannot declare top-level '([^']+)' because it is a host global\./.exec(error.message)?.[1]
  if (global !== undefined)
    return global === "path"
      ? "`path` is a built-in global here (Node's path module); name your variable something else, such as `file` or `p`."
      : `\`${global}\` is a built-in global here; name your variable something else.`
  const name = /^ReferenceError: Unknown identifier '([^']+)'\./.exec(error.message)?.[1]
  if (name === undefined) return
  if (name === "inputs" && !program.inputs)
    return "`inputs` only holds the `// @input:` blocks written in this same call's code, and this call has none."
  if (MISSING.has(name))
    return `\`${name}\` is a Node or browser global this runtime doesn't have; reach the system through \`tools\` (for example \`tools.shell\`).`
  // Only shell-style names: a lowercase one is more likely a JavaScript typo or a REPL `globalThis` read.
  const location = error.location
  if (
    location &&
    /^[A-Z_][A-Z0-9_]*$/.test(name) &&
    program.code
      .split("\n")
      [location.line - 1]?.slice(0, location.column - 1)
      .endsWith("${")
  )
    return `\`\${${name}}\` in a template literal is JavaScript, so \`${name}\` is read as a variable. For a shell variable write \`\\\${${name}}\`, or put the command in an input block.`
  // Assignments to the REPL's `globalThis` object never become bare variables, unlike in JavaScript.
  if (program.repl)
    return `If an earlier call set globalThis.${name}, read it as globalThis.${name}: only top-level declarations become variables in this REPL.`
}
