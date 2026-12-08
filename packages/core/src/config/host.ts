export * as ConfigHost from "./host.js"

import os from "os"
import type { ConfigDiscovery } from "./discovery.js"

/** Without `bun:ffi` (the Node build), assume Windows' default directory rather than trust the environment. */
export const windowsDirectory = () => "C:\\Windows"

/** Node can't read Windows owners or ACLs, so it trusts nothing in the Windows managed config folder. */
export const managedTrust = (_target: string): ConfigDiscovery.Trust => ({
  level: "untrusted",
  reason: "the trust check isn't available in this build",
})

/** Node reads the effective user's account name from the user database, never `$USER`. */
export const userName = () => os.userInfo().username
