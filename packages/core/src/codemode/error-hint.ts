export * as CodeModeErrorHint from "./error-hint.js"

// Node and web globals models reach for that this runtime doesn't provide. The hint only fires for a name the runtime
// reported unknown, so listing a name here never hides one it has.
const HOST_ONLY = new Set([
  "process",
  "require",
  "module",
  "exports",
  "__dirname",
  "__filename",
  "Buffer",
  "global",
  "window",
  "document",
  "navigator",
  "performance",
  "WebAssembly",
  "AbortSignal",
  "AbortController",
  "setImmediate",
])

/**
 * One line naming the likely cause of an `Unknown identifier` or top-level host-global error, which say only what failed.
 */
export function forMessage(message: string): string | undefined {
  const unknown = /Unknown identifier '([^']+)'/.exec(message)?.[1]
  if (unknown === "inputs")
    return "Hint: `inputs` is only defined when the call has a `// @input: <name> <<'TAG'` block; add one or write the value inline."
  if (unknown !== undefined && HOST_ONLY.has(unknown))
    return `Hint: \`${unknown}\` is a Node or web global that this runtime does not provide; use \`tools\` and the documented globals instead.`
  if (unknown !== undefined && /^[A-Z][A-Z0-9_]*$/.test(unknown))
    return `Hint: if \`${unknown}\` is a shell variable inside a JavaScript template literal, \`\${${unknown}}\` is read as JavaScript; escape it as \`\\\${${unknown}}\`.`
  const host = /Cannot declare top-level '([^']+)' because it is a host global/.exec(message)?.[1]
  if (host !== undefined)
    return `Hint: \`${host}\` is a built-in global of this runtime and can't be redeclared; use another name.`
  return undefined
}
