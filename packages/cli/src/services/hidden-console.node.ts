export * as HiddenConsole from "./hidden-console.node"

/** The Node build has no `bun:ffi`, so detached Windows services keep console-less behavior. */
export function attach(): number | undefined {
  return undefined
}
