export * as ConfigHost from "./host.js"

import os from "os"
import type { ConfigDiscovery } from "./discovery.js"

/** Without `bun:ffi` (the Node build), assume Windows' default directory rather than trust the environment. */
export const windowsDirectory = () => "C:\\Windows"

/**
 * Node can't read Windows owners or ACLs. Dropping managed policy would lift every restriction an administrator set, so
 * this build still loads the folder's opencode.json(c) unchecked (never its plugins or other files), as it did before
 * the check existed. Locking the folder down, as the enterprise docs describe, is what protects it here.
 */
export const managedTrust = (_target: string): ConfigDiscovery.Trust => ({
  level: "locked",
  reason: "the trust check isn't available in this build",
})

/** Node reads the effective user's account name from the user database, never `$USER`. */
export const userName = () => os.userInfo().username
