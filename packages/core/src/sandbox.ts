export * as Sandbox from "./sandbox.js"

import type { Document, Entry } from "@opencode/schema/config"
import type { Sandbox } from "@opencode/schema/sandbox"
import { MxcSandbox } from "./sandbox/mxc.js"

/** The sandbox that runs shell commands under these config entries, or undefined when commands run on the host. */
export function active(entries: readonly Entry[]) {
  const sandbox = deciding(entries)?.info.experimental?.sandbox
  return sandbox && sandbox.enabled !== false ? sandbox : undefined
}

/** Reports whether shell commands run from `directory` are sandboxed, the config file that decides it, and the policy. */
export function status(entries: readonly Entry[], directory: string): Sandbox.Status {
  const document = deciding(entries)
  const source = document?.path === undefined ? {} : { source: document.path }
  const sandbox = document?.info.experimental?.sandbox
  if (!sandbox || sandbox.enabled === false) return { enabled: false, ...source, problems: [] }
  return { enabled: true, ...source, ...MxcSandbox.inspect({ config: sandbox, directory }) }
}

// Read per field so a later config that sets other experimental options doesn't hide this one.
function deciding(entries: readonly Entry[]) {
  return entries.findLast(
    (entry): entry is Document => entry.type === "document" && entry.info.experimental?.sandbox !== undefined,
  )
}
