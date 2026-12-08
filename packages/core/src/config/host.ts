export * as ConfigHost from "./host.js"

import os from "os"

/** Without `bun:ffi` (the Node build), assume Windows' default directory rather than trust the environment. */
export const windowsDirectory = () => "C:\\Windows"

/**
 * Node can't read Windows owners or ACLs, so on Windows it trusts nothing in the managed config folder and loads none
 * of it. See host.bun.ts.
 */
export const managedTrust = (_target: string): "untrusted" | "owned" | "locked" =>
  process.platform === "win32" ? "untrusted" : "locked"

/** Node reads the effective user's account name from the user database, never `$USER`. */
export const userName = () => os.userInfo().username
